//! Chats, subagents and checkpoints stay on the CLI account that they are bound to.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Barrier, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::LiveConfig;
use zeal_core::bridge::{AgentCapability, CapabilityRegistry};
use zeal_core::orchestrator::{DelegationRequest, Orchestrator};
use zeal_core::permissions::canonicalize_with_ancestors;
use zeal_core::store::NewCheckpoint;
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckpointKind, ClientCommand, EventEnvelope, ServerEvent,
    TaskIsolation,
};

#[derive(Debug, Clone)]
struct Run {
    dir: Option<PathBuf>,
    resumed: Option<String>,
    writable: Vec<PathBuf>,
    denied: Vec<PathBuf>,
}

/// Stands in for Claude Code: it records how it was run and names a thread per account.
#[derive(Clone, Default)]
struct AccountBackend {
    runs: Arc<Mutex<Vec<Run>>>,
    dir: Option<PathBuf>,
    gate: Arc<Mutex<Option<Arc<Barrier>>>>,
}

fn thread_of(dir: Option<&Path>) -> String {
    let name = dir.and_then(Path::file_name);
    format!(
        "thread-{}",
        name.map_or("default".into(), |n| n.to_string_lossy())
    )
}

impl AgentBackend for AccountBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Claude
    }

    fn for_config_dir(&self, dir: &Path) -> Option<Arc<dyn AgentBackend>> {
        Some(Arc::new(Self {
            dir: Some(dir.to_path_buf()),
            ..self.clone()
        }))
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let policy = req.sandbox_policy.unwrap_or_else(|| panic!("a policy"));
        self.runs.lock().unwrap().push(Run {
            dir: self.dir.clone(),
            resumed: req.external_session_id,
            writable: policy.always_writable_roots,
            denied: policy.denied_read_paths,
        });
        let gate = self.gate.lock().unwrap().clone();
        Box::pin(async move {
            // Once when the run has started, and once to let it end.
            if let Some(gate) = gate {
                gate.wait().await;
                gate.wait().await;
            }
            let thread = thread_of(self.dir.as_deref());
            let _ = event_tx.send(BackendEvent::ExternalSessionId(thread)).await;
            Ok(())
        })
    }
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    work: PathBuf,
    other: PathBuf,
    backend: AccountBackend,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = canonicalize_with_ancestors(tmp.path());
        for name in ["repo", "state", "work", "other"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        Self {
            work: root.join("work"),
            other: root.join("other"),
            root,
            _tmp: tmp,
            backend: AccountBackend::default(),
        }
    }

    /// A new engine on the same database, as after a restart.
    fn engine(&self, accounts: &[(&str, &Path)]) -> CoreEngine {
        let mut config = ZealConfig::default();
        for (name, dir) in accounts {
            config
                .accounts
                .claude
                .insert((*name).to_string(), dir.to_path_buf());
        }
        let mut backends = BackendRegistry::new();
        backends.register(Arc::new(self.backend.clone()));
        let store = EventStore::open(&self.root.join("zeal.db")).unwrap();
        CoreEngine::with_shared_store(
            Arc::new(store),
            config,
            self.root.join("state"),
            backends,
            BackendKind::Claude,
        )
    }

    fn create(&self, account: Option<&Path>) -> ClientCommand {
        ClientCommand::CreateSession {
            workspace_root: self.root.join("repo").to_string_lossy().into_owned(),
            title: None,
            backend: Some(BackendKind::Claude),
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
            account: account.map(dir_string),
        }
    }

    async fn session(&self, engine: &CoreEngine, account: Option<&Path>) -> String {
        match engine.handle_command(self.create(account), true).await {
            Ok(CommandOutcome::Accepted {
                session_id: Some(id),
            }) => id,
            other => panic!("create failed: {other:?}"),
        }
    }

    fn runs(&self) -> Vec<Run> {
        self.backend.runs.lock().unwrap().clone()
    }
}

fn dir_string(dir: &Path) -> String {
    dir.to_string_lossy().into_owned()
}

fn send(session_id: &str) -> ClientCommand {
    ClientCommand::SendMessage {
        session_id: session_id.to_string(),
        content: "hello".to_string(),
    }
}

async fn finished(rx: &mut broadcast::Receiver<EventEnvelope>, mut turns: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while turns > 0 {
            if let ServerEvent::AgentStateChanged { state } = rx.recv().await.unwrap().event
                && state == "idle"
            {
                turns -= 1;
            }
        }
    })
    .await
    .expect("turns did not finish");
}

async fn turn(engine: &CoreEngine, session_id: &str) {
    let mut rx = engine.subscribe_broadcast();
    let outcome = engine.handle_command(send(session_id), true).await.unwrap();
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    finished(&mut rx, 1).await;
}

fn reason(outcome: CommandOutcome) -> String {
    match outcome {
        CommandOutcome::Rejected { reason } => reason,
        other => panic!("expected a rejection, got {other:?}"),
    }
}

#[tokio::test]
async fn chats_keep_their_account_across_turns_restarts_and_removal() {
    let fx = Fixture::new();
    let both: [(&str, &Path); 2] = [("Work", &fx.work), ("Other", &fx.other)];
    let engine = fx.engine(&both);

    // Choosing an account takes a user, and only a configured folder.
    let denied = engine.handle_command(fx.create(Some(&fx.work)), false);
    assert!(reason(denied.await.unwrap()).contains("privileged"));
    let unknown = engine.handle_command(fx.create(Some(&fx.root.join("repo"))), true);
    assert!(reason(unknown.await.unwrap()).contains("not set up"));

    let default = fx.session(&engine, None).await;
    let work = fx.session(&engine, Some(&fx.work)).await;
    assert_ne!(
        default, work,
        "a blank chat of another account is not reused"
    );

    // Two turns at once: each runs in its own folder.
    *fx.backend.gate.lock().unwrap() = Some(Arc::new(Barrier::new(2)));
    let mut rx = engine.subscribe_broadcast();
    engine.handle_command(send(&default), true).await.unwrap();
    engine.handle_command(send(&work), true).await.unwrap();
    finished(&mut rx, 2).await;
    *fx.backend.gate.lock().unwrap() = None;
    let runs = fx.runs();
    let run = |dir: Option<&Path>| {
        runs.iter()
            .find(|run| run.dir.as_deref() == dir)
            .unwrap_or_else(|| panic!("no run for {dir:?}"))
    };
    let named = run(Some(&fx.work));
    assert_eq!(named.writable, vec![fx.work.clone()]);
    assert!(named.denied.contains(&fx.other) && !named.denied.contains(&fx.work));
    let plain = run(None);
    assert!(plain.denied.contains(&fx.work) && plain.denied.contains(&fx.other));

    // After a restart each chat resumes its own thread in its own folder.
    drop(engine);
    let engine = fx.engine(&both);
    turn(&engine, &work).await;
    turn(&engine, &default).await;
    let runs = fx.runs();
    assert_eq!(runs[2].dir.as_deref(), Some(fx.work.as_path()));
    assert_eq!(runs[2].resumed.as_deref(), Some("thread-work"));
    assert_eq!(runs[3].dir, None);
    assert_eq!(runs[3].resumed.as_deref(), Some("thread-default"));

    // A removed account, a new folder under the old name and a missing folder all refuse.
    drop(engine);
    let engine = fx.engine(&[("Work", &fx.other)]);
    let outcome = engine.handle_command(send(&work), true).await.unwrap();
    assert!(reason(outcome).contains("not set up"));
    let engine = fx.engine(&both);
    std::fs::remove_dir(&fx.work).unwrap();
    let outcome = engine.handle_command(send(&work), true).await.unwrap();
    assert!(reason(outcome).contains("missing"));
    assert_eq!(fx.runs().len(), 4, "a refused message starts no CLI");

    std::fs::create_dir(&fx.work).unwrap();
    turn(&engine, &work).await;
    assert_eq!(fx.runs()[4].resumed.as_deref(), Some("thread-work"));
}

#[tokio::test]
async fn a_queued_turn_does_not_run_once_its_account_is_gone() {
    let fx = Fixture::new();
    let engine = fx.engine(&[("Work", &fx.work)]);
    let id = fx.session(&engine, Some(&fx.work)).await;
    let gate = Arc::new(Barrier::new(2));
    *fx.backend.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let mut rx = engine.subscribe_broadcast();
    engine.handle_command(send(&id), true).await.unwrap();
    gate.wait().await;
    let queued = engine.handle_command(send(&id), true).await.unwrap();
    assert!(
        matches!(queued, CommandOutcome::Accepted { .. }),
        "{queued:?}"
    );
    std::fs::remove_dir(&fx.work).unwrap();
    *fx.backend.gate.lock().unwrap() = None;
    gate.wait().await;
    finished(&mut rx, 2).await;

    assert_eq!(fx.runs().len(), 1, "the queued turn starts no CLI");
    let events = engine.events_since(&id, 0).await.unwrap();
    assert!(events.iter().any(|env| matches!(
        &env.event,
        ServerEvent::TurnInterrupted { reason, .. } if reason.contains("missing")
    )));
}

/// The task runs on the default account and stores its thread in the chat, which another
/// account must not resume.
#[tokio::test]
async fn a_chat_with_a_running_task_cannot_change_account() {
    let fx = Fixture::new();
    let engine = fx.engine(&[("Work", &fx.work)]);
    let gate = Arc::new(Barrier::new(2));
    *fx.backend.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let task = ClientCommand::EnqueueTask {
        workspace_root: dir_string(&fx.root.join("repo")),
        prompt: "look".to_string(),
        backend: Some(BackendKind::Claude),
        model: None,
        acp_agent: None,
        isolation: TaskIsolation::Local,
        autonomy_mode: AutonomyMode::Plan,
        verification_gate: None,
    };
    engine.handle_command(task, true).await.unwrap();
    engine.start_task_queue().await;
    tokio::time::timeout(Duration::from_secs(10), gate.wait())
        .await
        .expect("the task did not start");
    let store = EventStore::open(&fx.root.join("zeal.db")).unwrap();
    let id = store.list_session_summaries().unwrap()[0]
        .session_id
        .clone();
    let switch = ClientCommand::SwitchBackend {
        session_id: id.clone(),
        target_backend: BackendKind::Claude,
        target_model: None,
        target_acp_agent: None,
        target_reasoning_effort: None,
        reason: None,
        target_account: Some(dir_string(&fx.work)),
    };
    let outcome = engine.handle_command(switch, true).await.unwrap();
    assert!(reason(outcome).contains("background task"));
    assert_eq!(store.get_session(&id).unwrap().account, None);
    gate.wait().await;
}

#[tokio::test]
async fn only_an_explicit_switch_changes_the_account() {
    let fx = Fixture::new();
    let engine = fx.engine(&[("Work", &fx.work)]);
    let store = EventStore::open(&fx.root.join("zeal.db")).unwrap();
    let id = fx.session(&engine, Some(&fx.work)).await;
    turn(&engine, &id).await;

    let new_model = ClientCommand::SetSessionBackend {
        session_id: id.clone(),
        backend: BackendKind::Claude,
        model: Some("opus".to_string()),
        acp_agent: None,
        reasoning_effort: None,
    };
    engine.handle_command(new_model, true).await.unwrap();
    let session = store.get_session(&id).unwrap();
    assert_eq!(session.account, Some(dir_string(&fx.work)));
    assert_eq!(session.external_session_id.as_deref(), Some("thread-work"));

    let (checkpoint, _) = store
        .insert_checkpoint(&NewCheckpoint {
            session_id: &id,
            turn_seq: 0,
            kind: CheckpointKind::Safety,
            shadow_repo_path: "shadow",
            shadow_commit_oid: "commit",
            tree_oid: "tree",
            skipped_files: 0,
            skipped_paths: &[],
            protected_globs: &[],
            summary: "before",
        })
        .unwrap();
    assert_eq!(
        checkpoint.external_session_id.as_deref(),
        Some("thread-work")
    );

    let switch = ClientCommand::SwitchBackend {
        session_id: id.clone(),
        target_backend: BackendKind::Claude,
        target_model: None,
        target_acp_agent: None,
        target_reasoning_effort: None,
        reason: None,
        target_account: None,
    };
    engine.handle_command(switch, true).await.unwrap();
    let session = store.get_session(&id).unwrap();
    assert_eq!(session.account, None);
    assert_eq!(session.external_session_id, None);
    // Undoing a rewind cannot bring the thread of the other account back.
    let checkpoint = store.list_checkpoints(&id).unwrap().remove(0);
    assert_eq!(checkpoint.external_session_id, None);
    assert!(checkpoint.rewind_seed_pending);
}

#[tokio::test]
async fn a_subagent_on_the_same_agent_uses_the_chats_account() {
    let fx = Fixture::new();
    let engine = fx.engine(&[("Work", &fx.work)]);
    let id = fx.session(&engine, Some(&fx.work)).await;
    let cap = AgentCapability {
        agent_id: "parent-root".to_string(),
        session_id: id.clone(),
        workspace_root: fx.root.join("repo"),
        worktree_path: None,
        autonomy_mode: AutonomyMode::Plan,
        depth: 0,
        max_depth: 3,
        enabled_plugins: Default::default(),
    };
    let request = DelegationRequest {
        parent_session_id: id.clone(),
        parent_agent_id: None,
        prompt: "look".to_string(),
        backend: BackendKind::Claude,
        model: None,
        acp_agent: None,
        read_only: true,
    };
    let cancel = CancellationToken::new();
    let mut config = ZealConfig::default();
    config
        .accounts
        .claude
        .insert("Work".to_string(), fx.work.clone());
    let mut backends = BackendRegistry::new();
    backends.register(Arc::new(fx.backend.clone()));
    let orchestrator = Orchestrator::new(
        Arc::new(EventStore::open(&fx.root.join("zeal.db")).unwrap()),
        Arc::new(backends),
        Arc::new(CapabilityRegistry::new()),
        fx.root.join("state"),
        config.sandbox.clone(),
        None,
        broadcast::channel(64).0,
    )
    .with_live_config(LiveConfig::new(config));
    let child = orchestrator
        .spawn_child(request, &cap, None, &cancel)
        .await
        .unwrap();
    orchestrator
        .message_child(&child.agent_id, "again", &cap, None, &cancel)
        .await
        .unwrap();
    let runs = fx.runs();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run.dir.as_deref() == Some(&*fx.work)));
    assert_eq!(runs[1].resumed.as_deref(), Some("thread-work"));
}

#[test]
fn a_version_17_database_keeps_its_chats_on_the_default_account() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("zeal.db");
    let id = EventStore::open(&path)
        .unwrap()
        .create_session("repo", None)
        .unwrap()
        .id;
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "ALTER TABLE sessions DROP COLUMN account;
             ALTER TABLE agents DROP COLUMN account;
             PRAGMA user_version = 17;",
        )
        .unwrap();
    let session = EventStore::open(&path).unwrap().get_session(&id).unwrap();
    assert_eq!(session.account, None);
}
