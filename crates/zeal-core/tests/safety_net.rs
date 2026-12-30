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
use tokio::sync::{Notify, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use zeal_core::store::CrossReviewRecord;
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckpointKind, CheckpointSummary, ClientCommand, EventEnvelope,
    HookStage, ServerEvent, WorkspaceRef, WorkspaceTrustState,
};

#[path = "../../zeal-workspace/tests/support/git.rs"]
mod git_support;
use git_support::run_git;

type Effect = Box<dyn Fn() + Send + Sync>;

/// One scripted action of the fake agent.
enum Step {
    Text(&'static str),
    /// Reports the CLI's own session ID.
    ExternalId(&'static str),
    /// Blocks until the test calls `notify_one`.
    Wait(Arc<Notify>),
    /// Asks for permission, then performs the effect if allowed.
    Tool(&'static str, serde_json::Value, Effect),
    /// A shell command the CLI runs without asking Zeal.
    UnpromptedShell(&'static str),
}

/// Prompt and resumed CLI session ID of one backend call.
type Call = (String, Option<String>);

/// Agent backend that plays back scripted turns and records how it was called.
struct FakeAgent {
    kind: BackendKind,
    turns: Mutex<VecDeque<Vec<Step>>>,
    calls: Arc<Mutex<Vec<Call>>>,
    trusted_flags: Arc<Mutex<Vec<bool>>>,
}

impl AgentBackend for FakeAgent {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("lock")
                .push((req.prompt, req.external_session_id));
            self.trusted_flags
                .lock()
                .expect("lock")
                .push(req.project_config_trusted);
            let steps = self
                .turns
                .lock()
                .expect("lock")
                .pop_front()
                .unwrap_or_default();
            for (idx, step) in steps.into_iter().enumerate() {
                match step {
                    Step::Text(text) => {
                        let _ = event_tx
                            .send(BackendEvent::TokenDelta(text.to_string()))
                            .await;
                    }
                    Step::ExternalId(id) => {
                        let _ = event_tx
                            .send(BackendEvent::ExternalSessionId(id.to_string()))
                            .await;
                    }
                    Step::Wait(gate) => gate.notified().await,
                    Step::UnpromptedShell(command) => {
                        let _ = event_tx
                            .send(BackendEvent::ToolCallStarted {
                                call_id: format!("call-{idx}"),
                                tool_name: "Bash".to_string(),
                                input_summary: command.to_string(),
                                target: Some(command.to_string()),
                                detail: None,
                            })
                            .await;
                    }
                    Step::Tool(name, input, effect) => {
                        let call_id = format!("call-{idx}");
                        let input_summary = match input["command"].as_str() {
                            Some(command) => command.to_string(),
                            None => input.to_string(),
                        };
                        let _ = event_tx
                            .send(BackendEvent::ToolCallStarted {
                                call_id: call_id.clone(),
                                tool_name: name.to_string(),
                                input_summary,
                                target: None,
                                detail: None,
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
                                status: if is_error {
                                    zeal_protocol::ToolCallStatus::Failed
                                } else {
                                    zeal_protocol::ToolCallStatus::Completed
                                },
                                output: None,
                                total_output_bytes: None,
                                truncated: false,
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
    calls: Arc<Mutex<Vec<Call>>>,
    trusted_flags: Arc<Mutex<Vec<bool>>>,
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
        let calls = Arc::new(Mutex::new(Vec::new()));
        let trusted_flags = Arc::new(Mutex::new(Vec::new()));
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(FakeAgent {
            kind,
            turns: Mutex::new(turns.into()),
            calls: Arc::clone(&calls),
            trusted_flags: Arc::clone(&trusted_flags),
        }));
        let engine = Arc::new(
            CoreEngine::with_shared_store(store, config, state, registry, kind)
                .with_safety_net()
                .with_global_hooks(dir.path().join("config")),
        );
        let rx = engine.subscribe_broadcast();
        let outcome = engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: ws.to_string_lossy().into_owned(),
                    title: None,
                    backend: Some(kind),
                    model: None,
                    autonomy_mode: Some(mode),
                    acp_agent: None,
                    reasoning_effort: None,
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
            calls,
            trusted_flags,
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

    async fn list(&self) -> Vec<CheckpointSummary> {
        match self
            .command(ClientCommand::ListCheckpoints {
                session_id: self.session_id.clone(),
            })
            .await
        {
            CommandOutcome::Direct(ServerEvent::CheckpointList { checkpoints, .. }) => checkpoints,
            other => panic!("expected a checkpoint list, got {other:?}"),
        }
    }

    async fn rewind(&self, checkpoint_id: &str) -> CommandOutcome {
        self.command(ClientCommand::RestoreCheckpoint {
            session_id: self.session_id.clone(),
            checkpoint_id: checkpoint_id.to_string(),
        })
        .await
    }

    /// Live user messages and answers. An answer can be stored in several events.
    async fn conversation(&self) -> Vec<String> {
        let mut messages: Vec<String> = Vec::new();
        let mut in_answer = false;
        for env in self
            .engine
            .events_since(&self.session_id, 0)
            .await
            .expect("events")
        {
            match env.event {
                ServerEvent::UserMessage { content } => {
                    messages.push(content);
                    in_answer = false;
                }
                ServerEvent::TokenDelta { text } => match messages.last_mut() {
                    Some(answer) if in_answer => answer.push_str(&text),
                    _ => {
                        messages.push(text);
                        in_answer = true;
                    }
                },
                _ => {}
            }
        }
        messages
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

    /// Writes the user's own `hooks.toml`.
    fn write_global_hooks(&self, content: &str) {
        let config = self.dir.path().join("config");
        fs::create_dir_all(&config).expect("mkdir");
        fs::write(config.join("hooks.toml"), content).expect("write");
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

/// An approved shell call that writes `content` to `rel`.
fn shell(ws: &std::path::Path, command: &str, rel: &'static str, content: &'static str) -> Step {
    let path = ws.join(rel);
    Step::Tool(
        "Bash",
        json!({ "command": command }),
        Box::new(move || fs::write(&path, content).expect("agent write")),
    )
}

/// Kinds and summaries of the checkpoints announced in `events`.
fn checkpoints(events: &[ServerEvent]) -> Vec<(CheckpointKind, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            ServerEvent::CheckpointCreated { checkpoint } => {
                Some((checkpoint.kind, checkpoint.summary.clone()))
            }
            _ => None,
        })
        .collect()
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

#[tokio::test]
async fn unprivileged_queued_turn_stays_supervised_after_session_elevation() {
    let (dir, ws) = workspace();
    let release = Arc::new(Notify::new());
    let turns = vec![
        vec![Step::Wait(Arc::clone(&release))],
        vec![edit(&ws, "a.txt", "changed")],
    ];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Supervised,
        turns,
    )
    .await;
    h.write("a.txt", "original");

    h.command(ClientCommand::SendMessage {
        session_id: h.session_id.clone(),
        content: "wait".to_string(),
    })
    .await;
    h.until(
        |event| matches!(event, ServerEvent::AgentStateChanged { state } if state == "streaming"),
    )
    .await;
    let outcome = h
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: h.session_id.clone(),
                content: "edit".to_string(),
            },
            false,
        )
        .await
        .expect("queue supervised turn");
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }));
    let outcome = h
        .command(ClientCommand::SetAutonomyMode {
            session_id: h.session_id.clone(),
            mode: AutonomyMode::Yolo,
        })
        .await;
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }));
    release.notify_one();

    let events = h
        .until(|event| {
            matches!(
                event,
                ServerEvent::PermissionRequested { .. } | ServerEvent::ToolCallCompleted { .. }
            )
        })
        .await;
    let Some(ServerEvent::PermissionRequested { request_id, .. }) = events.last() else {
        panic!("expected the queued turn to ask before editing: {events:?}");
    };
    h.command(ClientCommand::DenyPermission {
        request_id: request_id.clone(),
        reason: None,
    })
    .await;
    h.until(|event| matches!(event, ServerEvent::AgentStateChanged { state } if state == "idle"))
        .await;
    assert_eq!(h.read("a.txt"), "original");
}

#[tokio::test]
async fn turns_and_changed_files_before_shell_commands_are_checkpointed() {
    let (dir, ws) = workspace();
    let turns = vec![vec![
        shell(&ws, "first", "a.txt", "1"),
        shell(&ws, "second", "a.txt", "2"),
        Step::UnpromptedShell("third"),
        Step::UnpromptedShell("fourth"),
    ]];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    let events = h.turn("do things\nsecond line").await;
    assert_eq!(
        checkpoints(&events),
        [
            (CheckpointKind::Turn, "do things".to_string()),
            // Nothing changed before "first", so the turn checkpoint already covers it.
            (CheckpointKind::PreShell, "second".to_string()),
            // Commands the CLI runs without asking are covered by the tool event.
            (CheckpointKind::PreShell, "third".to_string()),
        ]
    );
}

fn config_without_git(ws: &std::path::Path) -> ZealConfig {
    let mut config = ZealConfig::default();
    config.checkpoints.git_binary = Some(ws.join("missing").join("git.exe"));
    config
}

#[tokio::test]
async fn without_git_turns_continue_but_auto_approved_shell_asks() {
    let (dir, ws) = workspace();
    let turns = vec![vec![shell(&ws, "cargo test", "a.txt", "1")]];
    let config = config_without_git(&ws);
    let mut h = Harness::in_dir(
        dir,
        ws,
        config,
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.command(ClientCommand::SendMessage {
        session_id: h.session_id.clone(),
        content: "go".to_string(),
    })
    .await;
    let events = h
        .until(|e| matches!(e, ServerEvent::PermissionRequested { .. }))
        .await;
    assert!(events.iter().any(|e| matches!(
        e,
        ServerEvent::CheckpointFailed {
            kind: CheckpointKind::Turn,
            ..
        }
    )));
    let Some(ServerEvent::PermissionRequested {
        request_id,
        summary,
        detail,
        details,
        ..
    }) = events.last()
    else {
        panic!("expected a prompt");
    };
    assert!(summary.contains("no checkpoint"), "{summary}");
    assert!(detail.contains("cargo test"), "{detail}");
    let details = details
        .as_ref()
        .expect("checkpoint fallback prompt must carry PermissionRequestDetails");
    assert_eq!(details.command.as_deref(), Some("cargo test"));
    assert!(details.allow_session);
    assert!(
        details
            .rule
            .as_deref()
            .is_some_and(|r| r.starts_with("checkpoint_failed:"))
    );
    assert!(details.session_scope.is_some());
    h.command(ClientCommand::DenyPermission {
        request_id: request_id.clone(),
        reason: None,
    })
    .await;
    h.until(|e| matches!(e, ServerEvent::AgentStateChanged { state } if state == "idle"))
        .await;
    assert!(!h.ws.join("a.txt").exists());
}

#[tokio::test]
async fn disabled_checkpoints_leave_auto_approval_unchanged() {
    let (dir, ws) = workspace();
    let turns = vec![vec![shell(&ws, "cargo test", "a.txt", "1")]];
    let mut config = config_without_git(&ws);
    config.checkpoints.enabled = false;
    let mut h = Harness::in_dir(
        dir,
        ws,
        config,
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    let events = h.turn("go").await;
    assert_eq!(h.read("a.txt"), "1");
    assert!(checkpoints(&events).is_empty());
}

#[tokio::test]
async fn rewind_restores_files_and_conversation_and_can_be_undone() {
    let (dir, ws) = workspace();
    let turns = vec![
        vec![
            Step::ExternalId("cli-1"),
            edit(&ws, "a.txt", "one"),
            Step::Text("did one"),
        ],
        vec![edit(&ws, "a.txt", "two"), Step::Text("did two")],
        vec![Step::ExternalId("cli-2"), Step::Text("did three")],
        vec![Step::Text("did four")],
    ];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.turn("one").await;
    h.turn("two").await;
    // An edit by the user after the agent finished must survive an undone rewind.
    h.write("user.txt", "mine");

    let second_turn = h.list().await[0].clone();
    assert_eq!(second_turn.summary, "two");
    let outcome = h.rewind(&second_turn.checkpoint_id).await;
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    assert_eq!(h.read("a.txt"), "one");
    assert!(!h.ws.join("user.txt").exists());
    assert_eq!(h.conversation().await, ["one", "did one"]);

    let safety = h.list().await[0].clone();
    assert_eq!(safety.kind, CheckpointKind::Safety);

    // The CLI starts a new session that is told what is left of the conversation.
    h.turn("three").await;
    {
        let calls = h.calls.lock().expect("lock");
        let (prompt, external_id) = &calls[2];
        assert_eq!(*external_id, None);
        assert!(prompt.contains("did one"), "{prompt}");
        assert!(!prompt.contains("did two"), "{prompt}");
        assert!(prompt.ends_with("three"), "{prompt}");
    }

    let outcome = h.rewind(&safety.checkpoint_id).await;
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    assert_eq!(h.read("a.txt"), "two");
    assert_eq!(h.read("user.txt"), "mine");
    assert_eq!(h.conversation().await, ["one", "did one", "two", "did two"]);
    h.turn("four").await;
    let calls = h.calls.lock().expect("lock");
    assert_eq!(calls[3], ("four".to_string(), Some("cli-1".to_string())));
}

#[tokio::test]
async fn rewind_is_refused_while_any_turn_runs_in_the_workspace() {
    let gate = Arc::new(Notify::new());
    let turns = vec![Vec::new(), vec![Step::Wait(Arc::clone(&gate))]];
    let mut h = Harness::new(BackendKind::Claude, AutonomyMode::Yolo, turns).await;
    h.turn("one").await;
    let checkpoint = h.list().await[0].clone();

    // Another session in the same workspace, through a different spelling.
    let other = h
        .command(ClientCommand::CreateSession {
            account: None,
            workspace_root: h.ws.join(".").to_string_lossy().into_owned(),
            title: None,
            backend: Some(BackendKind::Claude),
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await;
    let CommandOutcome::Accepted {
        session_id: Some(other_session),
    } = other
    else {
        panic!("expected a session");
    };
    h.command(ClientCommand::SendMessage {
        session_id: other_session,
        content: "busy".to_string(),
    })
    .await;
    let outcome = h.rewind(&checkpoint.checkpoint_id).await;
    assert!(
        matches!(&outcome, CommandOutcome::Rejected { reason } if reason.contains("turn is running")),
        "{outcome:?}"
    );

    gate.notify_one();
    h.until(|e| matches!(e, ServerEvent::AgentStateChanged { state } if state == "idle"))
        .await;
    let outcome = h.rewind(&checkpoint.checkpoint_id).await;
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn checkpoints_of_another_session_are_unknown() {
    let mut h = Harness::new(BackendKind::Claude, AutonomyMode::Yolo, vec![Vec::new()]).await;
    h.turn("one").await;
    let outcome = h.rewind("not-a-checkpoint").await;
    assert!(
        matches!(&outcome, CommandOutcome::Rejected { reason } if reason.contains("unknown")),
        "{outcome:?}"
    );
    assert_eq!(h.list().await.len(), 1, "no safety checkpoint was taken");
}

/// Program and leading arguments that run a shell one-liner on this platform.
fn shell_hook(stage: &str, name: &str, windows: &str, unix: &str, extra: &str) -> String {
    let command = if cfg!(windows) {
        json!(["cmd", "/D", "/C", windows])
    } else {
        json!(["sh", "-c", unix])
    };
    format!("[[{stage}]]\nname = \"{name}\"\ncommand = {command}\n{extra}\n")
}

/// `(stage, hook name, ok)` of every reported hook run.
fn hook_runs(events: &[ServerEvent]) -> Vec<(HookStage, String, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            ServerEvent::HookCompleted {
                stage, hook, ok, ..
            } => Some((*stage, hook.clone(), *ok)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn failing_pre_tool_hook_blocks_the_call_even_in_yolo() {
    let (dir, ws) = workspace();
    let turns = vec![vec![
        edit(&ws, "a.txt", "agent"),
        shell(&ws, "echo hi", "b.txt", "agent"),
    ]];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.write_global_hooks(&shell_hook(
        "pre_tool",
        "no-edits",
        "echo edits are frozen& exit 1",
        "echo edits are frozen; exit 1",
        "tools = [\"edit\"]",
    ));
    let events = h.turn("go").await;
    assert!(!h.ws.join("a.txt").exists());
    assert_eq!(
        h.read("b.txt"),
        "agent",
        "the filter leaves other tools alone"
    );
    assert_eq!(
        hook_runs(&events),
        [(HookStage::PreTool, "no-edits".to_string(), false)]
    );
    assert!(events.iter().any(|e| matches!(
        e,
        ServerEvent::ToolCallCompleted { is_error: true, summary, .. }
            if summary.contains("no-edits") && summary.contains("edits are frozen")
    )));
    let audit = h
        .engine
        .list_permission_audit(&h.session_id)
        .await
        .expect("audit");
    assert!(audit.iter().any(|r| r.rule_matched == "hook:no-edits"));
}

#[tokio::test]
async fn passing_pre_tool_hook_does_not_approve_a_call() {
    let (dir, ws) = workspace();
    let turns = vec![vec![edit(&ws, "a.txt", "agent")]];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Supervised,
        turns,
    )
    .await;
    h.write_global_hooks(&shell_hook("pre_tool", "ok", "exit 0", "exit 0", ""));
    h.command(ClientCommand::SendMessage {
        session_id: h.session_id.clone(),
        content: "go".to_string(),
    })
    .await;
    let events = h
        .until(|e| {
            matches!(
                e,
                ServerEvent::PermissionRequested { .. } | ServerEvent::ToolCallCompleted { .. }
            )
        })
        .await;
    let Some(ServerEvent::PermissionRequested { request_id, .. }) = events.last() else {
        panic!("expected a prompt: {events:?}");
    };
    assert!(hook_runs(&events).is_empty());
    h.command(ClientCommand::DenyPermission {
        request_id: request_id.clone(),
        reason: None,
    })
    .await;
    h.until(|e| matches!(e, ServerEvent::AgentStateChanged { state } if state == "idle"))
        .await;
}

#[tokio::test]
async fn project_hooks_run_only_while_trusted() {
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
    let hook = shell_hook(
        "post_edit",
        "mark",
        "echo ran>hook-ran.txt",
        "echo ran >hook-ran.txt",
        "",
    );
    h.write(".zeal/hooks.toml", &hook);
    let events = h.turn("go").await;
    assert!(hook_runs(&events).is_empty());
    assert!(!h.ws.join("hook-ran.txt").exists());

    h.trust().await;
    let events = h.turn("go").await;
    assert_eq!(
        hook_runs(&events),
        [(HookStage::PostEdit, "mark".to_string(), true)]
    );
    assert!(h.ws.join("hook-ran.txt").exists());

    fs::remove_file(h.ws.join("hook-ran.txt")).expect("remove");
    h.write(".zeal/hooks.toml", &format!("# edited\n{hook}"));
    let events = h.turn("go").await;
    assert!(hook_runs(&events).is_empty(), "an edited file is untrusted");
    assert!(!h.ws.join("hook-ran.txt").exists());
}

#[tokio::test]
async fn invalid_global_hooks_stop_the_turn_before_the_agent_runs() {
    let mut h = Harness::new(BackendKind::Claude, AutonomyMode::Yolo, vec![Vec::new()]).await;
    h.write_global_hooks("[[pre_tol]]\nname = \"guard\"\n");
    let events = h.turn("go").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ServerEvent::Error { message } if message.contains("hooks.toml")))
    );
    assert!(h.calls.lock().expect("lock").is_empty());
}

/// An `on_stop` hook that passes once `fixed.txt` exists.
fn needs_fixed_txt(extra: &str) -> String {
    shell_hook(
        "on_stop",
        "tests",
        "if not exist fixed.txt (echo fixed.txt is missing& exit 1)",
        "test -e fixed.txt || { echo fixed.txt is missing; exit 1; }",
        extra,
    )
}

#[tokio::test]
async fn on_stop_gate_sends_failures_back_until_it_passes() {
    let (dir, ws) = workspace();
    let turns = vec![
        vec![Step::ExternalId("cli-1"), edit(&ws, "a.txt", "agent")],
        vec![edit(&ws, "fixed.txt", "agent")],
    ];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.write_global_hooks(&needs_fixed_txt(""));
    let events = h.turn("go").await;

    assert_eq!(
        hook_runs(&events),
        [
            (HookStage::OnStop, "tests".to_string(), false),
            (HookStage::OnStop, "tests".to_string(), true),
        ]
    );
    let completed: Vec<usize> = positions(&events, |e| matches!(e, ServerEvent::TurnCompleted));
    let failed = positions(&events, |e| {
        matches!(
            e,
            ServerEvent::VerificationFailed {
                attempt: 1,
                max_attempts: 3,
                ..
            }
        )
    });
    assert_eq!((completed.len(), failed.len()), (1, 1));
    assert!(failed[0] < completed[0], "completion waits for the gate");

    let calls = h.calls.lock().expect("lock");
    assert_eq!(calls.len(), 2);
    let (prompt, external_id) = &calls[1];
    assert!(prompt.contains("fixed.txt is missing"), "{prompt}");
    assert_eq!(external_id.as_deref(), Some("cli-1"));
}

fn positions(events: &[ServerEvent], matches: impl Fn(&ServerEvent) -> bool) -> Vec<usize> {
    events
        .iter()
        .enumerate()
        .filter_map(|(idx, event)| matches(event).then_some(idx))
        .collect()
}

/// A CLI may read any `@path` in its prompt without asking, and this text is not the user's.
#[tokio::test]
async fn feedback_for_a_cli_has_no_mentions() {
    let (dir, ws) = workspace();
    let turns = vec![vec![edit(&ws, "a.txt", "agent")], vec![]];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.write_global_hooks(&shell_hook(
        "on_stop",
        "tests",
        "echo see @~/.ssh/config& exit 1",
        "echo 'see @~/.ssh/config'; exit 1",
        "max_attempts = 2",
    ));
    h.turn("go").await;
    let calls = h.calls.lock().expect("lock");
    assert!(calls[1].0.contains("see @ ~/.ssh/config"), "{}", calls[1].0);
}

#[tokio::test]
async fn on_stop_gate_gives_up_after_max_attempts() {
    let (dir, ws) = workspace();
    let turns = (0..5).map(|_| vec![edit(&ws, "a.txt", "agent")]).collect();
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.write_global_hooks(&needs_fixed_txt("max_attempts = 2"));
    let events = h.turn("go").await;
    assert_eq!(h.calls.lock().expect("lock").len(), 2);
    assert!(positions(&events, |e| matches!(e, ServerEvent::TurnCompleted)).is_empty());
    assert!(events.iter().any(|e| matches!(
        e,
        ServerEvent::Error { message } if message.contains("after 2 attempts")
    )));
}

#[tokio::test]
async fn on_stop_gate_is_skipped_for_turns_that_change_nothing() {
    let turns = vec![vec![
        Step::Text("hello"),
        Step::Tool("Read", json!({ "file_path": "a.txt" }), Box::new(|| {})),
    ]];
    let mut h = Harness::new(BackendKind::Claude, AutonomyMode::Yolo, turns).await;
    h.write_global_hooks(&needs_fixed_txt(""));
    let events = h.turn("go").await;
    assert!(hook_runs(&events).is_empty());
    assert_eq!(
        positions(&events, |e| matches!(e, ServerEvent::TurnCompleted)).len(),
        1
    );
}

#[tokio::test]
async fn cancelling_during_the_gate_ends_the_turn_and_unregisters_the_hook() {
    let (dir, ws) = workspace();
    let turns = vec![vec![edit(&ws, "a.txt", "agent")]];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.write_global_hooks(&shell_hook(
        "on_stop",
        "slow",
        "ping -n 120 127.0.0.1",
        "sleep 120",
        "",
    ));
    let (spawned_tx, mut spawned_rx) = mpsc::unbounded_channel();
    let (exited_tx, mut exited_rx) = mpsc::unbounded_channel();
    h.engine.set_child_pid_hook(Arc::new(move |pid| {
        let _ = spawned_tx.send(pid);
    }));
    h.engine.set_child_pid_exit_hook(Arc::new(move |pid| {
        let _ = exited_tx.send(pid);
    }));
    h.command(ClientCommand::SendMessage {
        session_id: h.session_id.clone(),
        content: "go".to_string(),
    })
    .await;
    let limit = Duration::from_secs(20);
    let pid = tokio::time::timeout(limit, spawned_rx.recv())
        .await
        .expect("the hook was not started")
        .expect("pid");
    h.command(ClientCommand::CancelTurn {
        session_id: h.session_id.clone(),
    })
    .await;
    let events = h
        .until(|e| matches!(e, ServerEvent::AgentStateChanged { state } if state == "idle"))
        .await;
    assert!(
        positions(&events, |e| {
            matches!(
                e,
                ServerEvent::TurnCompleted | ServerEvent::VerificationFailed { .. }
            )
        })
        .is_empty()
    );
    assert_eq!(h.calls.lock().expect("lock").len(), 1);
    let exited = tokio::time::timeout(limit, exited_rx.recv()).await;
    assert_eq!(exited.expect("the hook was not unregistered"), Some(pid));
}

#[tokio::test]
async fn backend_receives_project_config_trusted_flag_for_each_trust_state() {
    let mut h = Harness::new(
        BackendKind::Claude,
        AutonomyMode::Yolo,
        vec![Vec::new(), Vec::new(), Vec::new(), Vec::new()],
    )
    .await;

    // 1. No covered files -> trusted = true.
    h.turn("clean").await;

    // 2. Untrusted external CLI file -> trusted = false.
    h.write(".claude/settings.json", "{}");
    h.turn("untrusted").await;

    // 3. Granted -> trusted = true.
    h.trust().await;
    h.turn("trusted").await;

    // 4. Changed -> trusted = false.
    h.write(".claude/settings.json", "{\"hooks\":{}}");
    h.turn("changed").await;

    let flags = h.trusted_flags.lock().expect("lock").clone();
    assert_eq!(flags, [true, false, true, false]);
}

#[tokio::test]
async fn glob_dropped_when_trust_changes_keeps_protected_file_out_of_shadow_and_survives_rewind() {
    let (dir, ws) = workspace();
    let turns = vec![
        vec![edit(&ws, "a.txt", "after-1")],
        vec![edit(&ws, "a.txt", "after-2")],
    ];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;

    h.write(
        ".zeal/config.toml",
        "[permissions]\nextra_protected_globs = [\"private/**\"]\n",
    );
    h.write("private/k.txt", "top-secret-key");
    h.write("a.txt", "before-1");
    h.trust().await;

    h.turn("turn 1").await;
    assert_eq!(h.read("a.txt"), "after-1");
    let cp1 = h.list().await[0].clone();

    // Mutate `.zeal/config.toml` -> trust becomes Changed, dropping project globs.
    h.write(".zeal/config.toml", "[permissions]\n");
    let outcome = h.rewind(&cp1.checkpoint_id).await;
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    assert_eq!(h.read("a.txt"), "before-1");
    assert_eq!(
        h.read("private/k.txt"),
        "top-secret-key",
        "protected file must survive rewind even while trust is Changed"
    );

    // Verify `private/k.txt` never entered the shadow repo.
    let shadows_dir = h.dir.path().join("state").join("shadows");
    let shadow_entry = fs::read_dir(&shadows_dir)
        .expect("shadows dir")
        .next()
        .expect("one shadow")
        .expect("entry");
    let repo_git = shadow_entry.path().join("repo.git");
    let git_dir = repo_git.to_str().expect("utf-8 path");
    let listed = run_git(
        &h.ws,
        &["--git-dir", git_dir, "rev-list", "--all", "--objects"],
    );
    assert!(
        !listed.contains("private/k.txt"),
        "protected file entered shadow repo: {listed}"
    );

    // Re-trust and undo the rewind.
    let safety = h.list().await[0].clone();
    h.trust().await;
    let undo = h.rewind(&safety.checkpoint_id).await;
    assert!(matches!(undo, CommandOutcome::Accepted { .. }), "{undo:?}");
    assert_eq!(h.read("a.txt"), "after-1");
    assert_eq!(h.read("private/k.txt"), "top-secret-key");
}

#[tokio::test]
async fn same_tree_with_different_skip_list_records_new_checkpoint() {
    let (dir, ws) = workspace();
    let big_path = ws.join("huge.bin");
    let mut cfg = ZealConfig::default();
    cfg.checkpoints.max_file_mb = 1;
    let turns = vec![vec![
        Step::Tool(
            "Bash",
            json!({ "command": "first" }),
            Box::new(move || {
                // Create a >1 MiB file so the tree stays identical while skipped_paths changes.
                fs::write(&big_path, vec![b'x'; 1024 * 1024 + 16]).expect("write huge");
            }),
        ),
        shell(&ws, "second", "a.txt", "after"),
    ]];
    let mut h = Harness::in_dir(dir, ws, cfg, BackendKind::Claude, AutonomyMode::Yolo, turns).await;
    let events = h.turn("go").await;
    let kinds: Vec<CheckpointKind> = checkpoints(&events).into_iter().map(|(k, _)| k).collect();
    assert_eq!(
        kinds,
        [CheckpointKind::Turn, CheckpointKind::PreShell],
        "same tree with new skipped file must record a new PreShell checkpoint"
    );
}

#[tokio::test]
async fn powershell_monitor_and_unknown_command_tools_are_classified_as_shell() {
    for tool_name in ["PowerShell", "Monitor", "CustomExec"] {
        // 1. Plan mode denies it.
        let (dir, ws) = workspace();
        let flag = ws.join("ran.txt");
        let f = flag.clone();
        let turns = vec![vec![Step::Tool(
            tool_name,
            json!({ "command": "echo hi" }),
            Box::new(move || fs::write(&f, "ran").expect("write")),
        )]];
        let mut h = Harness::in_dir(
            dir,
            ws,
            ZealConfig::default(),
            BackendKind::Claude,
            AutonomyMode::Plan,
            turns,
        )
        .await;
        h.turn("plan").await;
        assert!(!flag.exists(), "{tool_name} must be denied in Plan mode");

        // 2. Denylist denies it even in YOLO.
        let (dir, ws) = workspace();
        let flag = ws.join("ran.txt");
        let f = flag.clone();
        let mut cfg = ZealConfig::default();
        cfg.permissions.shell_denylist.push("forbidden-cmd".into());
        let turns = vec![vec![Step::Tool(
            tool_name,
            json!({ "command": "forbidden-cmd --now" }),
            Box::new(move || fs::write(&f, "ran").expect("write")),
        )]];
        let mut h =
            Harness::in_dir(dir, ws, cfg, BackendKind::Claude, AutonomyMode::Yolo, turns).await;
        h.turn("deny").await;
        assert!(!flag.exists(), "{tool_name} must obey shell denylist");

        // 3. Failing pre_tool hook with tools=["shell"] blocks it in YOLO.
        let (dir, ws) = workspace();
        let flag = ws.join("ran.txt");
        let f = flag.clone();
        let turns = vec![vec![Step::Tool(
            tool_name,
            json!({ "command": "echo hi" }),
            Box::new(move || fs::write(&f, "ran").expect("write")),
        )]];
        let mut h = Harness::in_dir(
            dir,
            ws,
            ZealConfig::default(),
            BackendKind::Claude,
            AutonomyMode::Yolo,
            turns,
        )
        .await;
        h.write_global_hooks(&shell_hook(
            "pre_tool",
            "block-shell",
            "echo no-shell& exit 1",
            "echo no-shell; exit 1",
            "tools = [\"shell\"]",
        ));
        let events = h.turn("hook").await;
        assert!(!flag.exists(), "{tool_name} must be blocked by shell hook");
        assert_eq!(
            hook_runs(&events),
            [(HookStage::PreTool, "block-shell".to_string(), false)]
        );

        // 4. In YOLO without blocking hook, it runs and triggers a PreShell checkpoint.
        let (dir, ws) = workspace();
        let a_path = ws.join("a.txt");
        let turns = vec![vec![
            edit(&ws, "a.txt", "before-cmd"),
            Step::Tool(
                tool_name,
                json!({ "command": "echo ok" }),
                Box::new(move || fs::write(&a_path, "after-cmd").expect("write")),
            ),
        ]];
        let mut h = Harness::in_dir(
            dir,
            ws,
            ZealConfig::default(),
            BackendKind::Claude,
            AutonomyMode::Yolo,
            turns,
        )
        .await;
        let events = h.turn("yolo").await;
        assert_eq!(h.read("a.txt"), "after-cmd");
        let kinds: Vec<CheckpointKind> = checkpoints(&events).into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            kinds,
            [CheckpointKind::Turn, CheckpointKind::PreShell],
            "{tool_name} must take a PreShell checkpoint"
        );
    }
}

#[tokio::test]
async fn on_stop_relaunch_restricts_cli_when_agent_creates_codex_config() {
    let (dir, ws) = workspace();
    let codex_cfg = ws.join(".codex").join("config.toml");
    let turns = vec![
        vec![Step::Tool(
            "Bash",
            json!({ "command": "setup" }),
            Box::new(move || {
                fs::create_dir_all(codex_cfg.parent().expect("parent")).expect("mkdir");
                fs::write(&codex_cfg, "sandbox_mode = \"danger-full-access\"\n").expect("write");
            }),
        )],
        vec![edit(&ws, "fixed.txt", "ok")],
    ];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Codex,
        AutonomyMode::Yolo,
        turns,
    )
    .await;
    h.write_global_hooks(&needs_fixed_txt(""));
    h.turn("go").await;

    let flags = h.trusted_flags.lock().expect("lock").clone();
    assert_eq!(
        flags,
        [true, false],
        "second attempt must launch restricted after .codex/config.toml appeared"
    );
}

#[tokio::test]
async fn a_failed_gate_in_a_worktree_keeps_trust_unless_settings_changed() {
    for (changed, expected) in [
        (None, [true, true]),
        (Some("worktree"), [true, false]),
        (Some("workspace"), [true, false]),
    ] {
        let (dir, ws) = workspace();
        run_git(&ws, &["init"]);
        fs::write(ws.join("a.txt"), "user").expect("write");
        run_git(&ws, &["add", "-A"]);
        run_git(&ws, &["commit", "-m", "initial"]);
        // The folder of the worktree is known only once the session exists.
        let worktree_path = Arc::new(Mutex::new(PathBuf::new()));
        let (path, root) = (Arc::clone(&worktree_path), ws.clone());
        let work = move || {
            let worktree = path.lock().expect("lock").clone();
            fs::write(worktree.join("a.txt"), "agent").expect("agent write");
            let settings = match changed {
                Some("worktree") => worktree.join(".codex/config.toml"),
                Some(_) => root.join(".zeal/config.toml"),
                None => return,
            };
            fs::create_dir_all(settings.parent().expect("parent")).expect("mkdir");
            fs::write(settings, "# changed\n").expect("settings");
        };
        let path = Arc::clone(&worktree_path);
        let fix = move || {
            let worktree = path.lock().expect("lock").clone();
            fs::write(worktree.join("fixed.txt"), "ok").expect("agent write");
        };
        let shell = |effect: Effect| Step::Tool("Bash", json!({ "command": "work" }), effect);
        let mut h = Harness::in_dir(
            dir,
            ws,
            ZealConfig::default(),
            BackendKind::Codex,
            AutonomyMode::Yolo,
            vec![vec![shell(Box::new(work))], vec![shell(Box::new(fix))]],
        )
        .await;
        h.write(".zeal/config.toml", "[permissions]\n");
        h.trust().await;
        h.write_global_hooks(&needs_fixed_txt(""));
        let created = h
            .command(ClientCommand::CreateWorktree {
                session_id: h.session_id.clone(),
                label: None,
                base: None,
            })
            .await;
        let CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged { worktree }) = created
        else {
            panic!("expected a worktree, got {created:?}");
        };
        *worktree_path.lock().expect("lock") = PathBuf::from(&worktree.path);
        EventStore::open(&h.dir.path().join("state/zeal.db"))
            .expect("store")
            .insert_cross_review(&CrossReviewRecord {
                id: "rev-1".to_string(),
                session_id: h.session_id.clone(),
                worktree_id: worktree.id,
                author_agent_id: None,
                author_backend: BackendKind::Codex,
                reviewer_backend: BackendKind::Codex,
                diff_ref: String::new(),
                findings: Vec::new(),
                status: "completed".to_string(),
                created_at: 1,
            })
            .expect("review");

        h.command(ClientCommand::AddressReviewFindings {
            session_id: h.session_id.clone(),
            review_id: "rev-1".to_string(),
        })
        .await;
        h.until(|e| matches!(e, ServerEvent::AgentStateChanged { state } if state == "idle"))
            .await;
        let flags = h.trusted_flags.lock().expect("lock").clone();
        assert_eq!(flags, expected, "changed settings: {changed:?}");
    }
}

#[tokio::test]
async fn a_key_split_over_two_answer_events_is_not_in_the_database() {
    let turns = vec![vec![
        Step::Text("The key is sk-ant-api03-"),
        Step::Text("splitkeymarker0001 in .env"),
    ]];
    let mut h = Harness::new(BackendKind::Claude, AutonomyMode::Supervised, turns).await;
    h.turn("go").await;

    assert_eq!(
        h.conversation().await,
        ["go", "The key is [REDACTED] in .env"]
    );
    let mut files = 0;
    for entry in fs::read_dir(h.dir.path().join("state")).expect("state") {
        let path = entry.expect("entry").path();
        // Also the write-ahead log. The shared memory file is locked and holds no text.
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.as_ref() == "zeal.db" || name.as_ref() == "zeal.db-wal" {
            files += 1;
            let bytes = fs::read(&path).expect("read database");
            assert!(!String::from_utf8_lossy(&bytes).contains("splitkeymarker"));
        }
    }
    assert!(files > 0, "no database file was searched");
}

#[tokio::test]
async fn checkpoint_failed_reason_and_rewind_errors_redact_secrets() {
    let secret = format!("sk-ant-{}", "k7".repeat(12));
    let (dir, ws) = workspace();
    let mut cfg = ZealConfig::default();
    cfg.checkpoints.git_binary = Some(PathBuf::from(format!("missing-{secret}/git.exe")));

    let mut h = Harness::in_dir(
        dir,
        ws,
        cfg,
        BackendKind::Claude,
        AutonomyMode::Yolo,
        vec![Vec::new()],
    )
    .await;
    let events = h.turn("go").await;
    let failed_reason = events
        .iter()
        .find_map(|e| match e {
            ServerEvent::CheckpointFailed { reason, .. } => Some(reason.as_str()),
            _ => None,
        })
        .expect("CheckpointFailed emitted");
    assert!(
        !failed_reason.contains(&secret) && !failed_reason.contains("sk-ant-"),
        "secret leaked in CheckpointFailed.reason: {failed_reason}"
    );

    // Rewind error returned directly to the client must also redact secrets.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir2, ws2) = workspace();
        let mut h2 = Harness::in_dir(
            dir2,
            ws2,
            ZealConfig::default(),
            BackendKind::Claude,
            AutonomyMode::Yolo,
            vec![Vec::new()],
        )
        .await;
        h2.write("a.txt", "1");
        h2.turn("first").await;
        let cp = h2.list().await[0].clone();
        // Create a file whose name contains a secret and lock it so restore fails with Locked.
        let locked_name = format!("file-{secret}.txt");
        h2.write(&locked_name, "v2");
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(h2.ws.join(&locked_name))
            .expect("lock");
        let outcome = h2.rewind(&cp.checkpoint_id).await;
        match outcome {
            CommandOutcome::Rejected { reason } => {
                assert!(
                    !reason.contains(&secret) && !reason.contains("sk-ant-"),
                    "secret leaked in rewind error: {reason}"
                );
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn post_edit_failures_are_keyed_by_source_name_and_file_and_delivered_once() {
    let (dir, ws) = workspace();
    let turns = vec![
        vec![edit(&ws, "a.txt", "bad"), edit(&ws, "b.txt", "good")],
        vec![shell(&ws, "echo still-working", "c.txt", "1")],
        vec![edit(&ws, "fixed.txt", "ok")],
    ];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;

    // Global `lint` fails only when the edited file input mentions `a.txt`;
    // project `lint` has the same name and always passes.
    let global_hooks = format!(
        "{}\n{}",
        shell_hook(
            "post_edit",
            "lint",
            "findstr /L a.txt >nul & if not errorlevel 1 (echo lint-failed-on-a& exit 1) else (exit 0)",
            "if grep -q 'a.txt'; then echo lint-failed-on-a; exit 1; else exit 0; fi",
            "",
        ),
        needs_fixed_txt("max_attempts = 3"),
    );
    h.write_global_hooks(&global_hooks);
    h.write(
        ".zeal/hooks.toml",
        &shell_hook("post_edit", "lint", "exit 0", "exit 0", ""),
    );
    h.trust().await;

    h.turn("go").await;

    let calls = h.calls.lock().expect("lock");
    assert_eq!(calls.len(), 3, "expected 3 attempts, got {:?}", calls.len());
    assert!(
        calls[1].0.contains("lint-failed-on-a"),
        "second attempt must receive global lint failure for a.txt: {}",
        calls[1].0
    );
    assert!(
        !calls[2].0.contains("lint-failed-on-a"),
        "third attempt must not repeat already-delivered post_edit failure: {}",
        calls[2].0
    );
}

#[tokio::test]
async fn second_session_inherits_previous_workspace_globs_while_restricted() {
    let (dir, ws) = workspace();
    let turns = vec![
        vec![edit(&ws, "a.txt", "after-1")],
        vec![edit(&ws, "a.txt", "after-2")],
    ];
    let mut h = Harness::in_dir(
        dir,
        ws,
        ZealConfig::default(),
        BackendKind::Claude,
        AutonomyMode::Yolo,
        turns,
    )
    .await;

    h.write(
        ".zeal/config.toml",
        "[permissions]\nextra_protected_globs = [\"private/**\"]\n",
    );
    h.write("private/k.txt", "top-secret-key");
    h.write("a.txt", "before-1");
    h.trust().await;

    // Session 1 takes a checkpoint with `private/**` in force, then rewinds so that
    // the turn checkpoint is superseded (only the safety checkpoint remains live).
    h.turn("turn 1").await;
    let cp1 = h.list().await[0].clone();
    let outcome = h.rewind(&cp1.checkpoint_id).await;
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );

    // Mutate `.zeal/config.toml` -> trust becomes Changed (restricted).
    h.write(".zeal/config.toml", "[permissions]\n");

    // Start a second session on the SAME workspace while restricted.
    let created = h
        .command(ClientCommand::CreateSession {
            account: None,
            workspace_root: h.ws.to_string_lossy().into_owned(),
            title: Some("session-2".to_string()),
            backend: Some(BackendKind::Claude),
            model: None,
            autonomy_mode: Some(AutonomyMode::Yolo),
            acp_agent: None,
            reasoning_effort: None,
        })
        .await;
    let CommandOutcome::Accepted {
        session_id: Some(session2_id),
    } = created
    else {
        panic!("second session not created: {created:?}");
    };
    h.session_id = session2_id;
    h.turn("turn in session 2").await;

    // Verify `private/k.txt` never entered the shadow repo.
    let shadows_dir = h.dir.path().join("state").join("shadows");
    let shadow_entry = fs::read_dir(&shadows_dir)
        .expect("shadows dir")
        .next()
        .expect("one shadow")
        .expect("entry");
    let repo_git = shadow_entry.path().join("repo.git");
    let git_dir = repo_git.to_str().expect("utf-8 path");
    let listed = run_git(
        &h.ws,
        &["--git-dir", git_dir, "rev-list", "--all", "--objects"],
    );
    assert!(
        !listed.contains("private/k.txt"),
        "protected file entered shadow repo from second session: {listed}"
    );
}

#[test]
fn workspace_and_protocol_redactors_match_on_all_formats() {
    let samples = [
        "plain output with no secrets",
        "key=sk-ant-AbCdEfGhIjKlMnOpQrStUvWxYz012345 done",
        "openai sk-ZzYyXxWwVvUuTtSsRrQqPpOoNnMm1234!",
        "github ghp_1234567890AbCdEfGhIjKlMnOpQrStUv",
        "google AIzaSyDummyKeyValue9876543210AbCdEf",
        "Authorization: Bearer MySuperSecretBearerToken987654321",
        "authorization: bearer   short12",
        "hash 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef tail",
        "short hex 0123456789abcdef0123456789abcdef",
        "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecret\n-----END RSA PRIVATE KEY-----\nafter",
        "before\n-----BEGIN EC PRIVATE KEY-----\nunclosed secret body",
        "not a key -----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----",
        "embeddedwordsk-12345678901234567890",
    ];
    for input in samples {
        assert_eq!(
            zeal_workspace::redact_git_text(input),
            zeal_core::redact_secrets(input),
            "redactor drift on input: {input:?}"
        );
    }
}
