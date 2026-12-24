//! Engine-level tests for workspace trust, checkpoints, rewind, and hooks.

use serde_json::json;
use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, ServerEvent, WorkspaceRef,
    WorkspaceTrustState,
};

type Effect = Box<dyn Fn() + Send + Sync>;

/// One scripted action of the fake agent.
enum Step {
    /// Asks for permission, then performs the effect if allowed.
    Tool(&'static str, serde_json::Value, Effect),
}

/// Agent backend that plays back scripted turns.
struct FakeAgent {
    kind: BackendKind,
    turns: Mutex<VecDeque<Vec<Step>>>,
}

impl AgentBackend for FakeAgent {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let steps = self
                .turns
                .lock()
                .expect("lock")
                .pop_front()
                .unwrap_or_default();
            for (idx, step) in steps.into_iter().enumerate() {
                match step {
                    Step::Tool(name, input, effect) => {
                        let call_id = format!("call-{idx}");
                        let _ = event_tx
                            .send(BackendEvent::ToolCallStarted {
                                call_id: call_id.clone(),
                                tool_name: name.to_string(),
                                input_summary: input.to_string(),
                            })
                            .await;
                        let reply = on_permission(BackendPermissionQuery {
                            request_id: call_id.clone(),
                            tool_name: name.to_string(),
                            input,
                        })
                        .await;
                        let (is_error, summary) = match reply {
                            BackendPermissionReply::Allow { .. } => {
                                effect();
                                (false, "ok".to_string())
                            }
                            BackendPermissionReply::Deny { message } => (true, message),
                        };
                        let _ = event_tx
                            .send(BackendEvent::ToolCallCompleted {
                                call_id,
                                is_error,
                                summary,
                            })
                            .await;
                    }
                }
            }
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

struct Harness {
    dir: TempDir,
    ws: PathBuf,
    engine: Arc<CoreEngine>,
    rx: broadcast::Receiver<EventEnvelope>,
    session_id: String,
}

impl Harness {
    async fn new(kind: BackendKind, mode: AutonomyMode, turns: Vec<Vec<Step>>) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).expect("ws");
        Self::in_dir(dir, ws, ZealConfig::default(), kind, mode, turns).await
    }

    async fn in_dir(
        dir: TempDir,
        ws: PathBuf,
        config: ZealConfig,
        kind: BackendKind,
        mode: AutonomyMode,
        turns: Vec<Vec<Step>>,
    ) -> Self {
        let state = dir.path().join("state");
        let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("store"));
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(FakeAgent {
            kind,
            turns: Mutex::new(turns.into()),
        }));
        let engine = Arc::new(CoreEngine::with_shared_store(
            store, config, state, registry, kind,
        ));
        let rx = engine.subscribe_broadcast();
        let outcome = engine
            .handle_command(
                ClientCommand::CreateSession {
                    workspace_root: ws.to_string_lossy().into_owned(),
                    title: None,
                    backend: Some(kind),
                    model: None,
                    autonomy_mode: Some(mode),
                },
                true,
            )
            .await
            .expect("create session");
        let CommandOutcome::Accepted {
            session_id: Some(session_id),
        } = outcome
        else {
            panic!("session was not created: {outcome:?}");
        };
        Self {
            dir,
            ws,
            engine,
            rx,
            session_id,
        }
    }

    async fn command(&self, cmd: ClientCommand) -> CommandOutcome {
        self.engine
            .handle_command(cmd, true)
            .await
            .expect("command")
    }

    /// Sends a message and returns every event up to and including `idle`.
    async fn turn(&mut self, content: &str) -> Vec<ServerEvent> {
        self.command(ClientCommand::SendMessage {
            session_id: self.session_id.clone(),
            content: content.to_string(),
        })
        .await;
        self.until(|e| matches!(e, ServerEvent::AgentStateChanged { state } if state == "idle"))
            .await
    }

    async fn until(&mut self, done: impl Fn(&ServerEvent) -> bool) -> Vec<ServerEvent> {
        let mut events = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let event = self.rx.recv().await.expect("broadcast").event;
                let last = done(&event);
                events.push(event);
                if last {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for event");
        events
    }

    async fn trust(&self) {
        let workspace = WorkspaceRef::Session {
            session_id: self.session_id.clone(),
        };
        let status = self
            .command(ClientCommand::GetWorkspaceTrust {
                workspace: workspace.clone(),
            })
            .await;
        let CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
            bundle_sha256: Some(bundle_sha256),
            ..
        }) = status
        else {
            panic!("expected a trust status with a hash: {status:?}");
        };
        let granted = self
            .command(ClientCommand::TrustWorkspace {
                workspace,
                bundle_sha256,
            })
            .await;
        assert!(
            matches!(
                granted,
                CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
                    state: WorkspaceTrustState::Trusted,
                    ..
                })
            ),
            "{granted:?}"
        );
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.ws.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, content).expect("write");
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.ws.join(rel)).expect("read")
    }
}

/// An edit tool call that writes `content` to `rel` when allowed.
fn edit(ws: &std::path::Path, rel: &'static str, content: &'static str) -> Step {
    let path = ws.join(rel);
    Step::Tool(
        "Edit",
        json!({ "file_path": rel }),
        Box::new(move || fs::write(&path, content).expect("agent write")),
    )
}

fn workspace() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).expect("ws");
    (dir, ws)
}

#[tokio::test]
async fn untrusted_project_config_limits_even_yolo_to_plan_until_trusted() {
    let (dir, ws) = workspace();
    let turns = (0..3).map(|_| vec![edit(&ws, "a.txt", "agent")]).collect();
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.write("a.txt", "user");
    h.write(".zeal/config.toml", "[permissions]\n");

    let events = h.turn("edit").await;
    assert_eq!(h.read("a.txt"), "user");
    assert!(events.iter().any(|e| matches!(
        e,
        ServerEvent::WorkspaceTrustStatus {
            state: WorkspaceTrustState::Untrusted,
            files,
            ..
        } if files.is_empty()
    )));

    h.trust().await;
    h.turn("edit").await;
    assert_eq!(h.read("a.txt"), "agent");

    h.write("a.txt", "user");
    h.write(
        ".zeal/config.toml",
        "[permissions]\nshell_denylist = [\"x\"]\n",
    );
    h.turn("edit").await;
    assert_eq!(h.read("a.txt"), "user", "changed config is untrusted again");
    drop(h.dir);
}

#[tokio::test]
async fn trust_commands_require_a_privileged_caller() {
    let h = Harness::new(BackendKind::Claude, AutonomyMode::Supervised, Vec::new()).await;
    h.write(".zeal/config.toml", "[permissions]\n");
    let workspace = WorkspaceRef::Path {
        workspace_root: h.ws.to_string_lossy().into_owned(),
    };
    for cmd in [
        ClientCommand::TrustWorkspace {
            workspace: workspace.clone(),
            bundle_sha256: "0".repeat(64),
        },
        ClientCommand::RevokeWorkspaceTrust { workspace },
        ClientCommand::RestoreCheckpoint {
            session_id: h.session_id.clone(),
            checkpoint_id: "x".to_string(),
        },
    ] {
        let outcome = h.engine.handle_command(cmd, false).await.expect("command");
        assert!(
            matches!(&outcome, CommandOutcome::Rejected { reason } if reason.contains("privileged")),
            "{outcome:?}"
        );
    }
}
