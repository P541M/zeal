use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::bridge::{AgentCapability, CapabilityRegistry};
use zeal_core::orchestrator::{DelegationRequest, Orchestrator};
use zeal_core::{BackendRegistry, EventStore, ZealConfig};
use zeal_protocol::{AutonomyMode, BackendKind, EventEnvelope, ServerEvent};

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git command");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@zeal.local"]);
    run(&["config", "user.name", "Zeal Test"]);
    std::fs::write(dir.join("README.md"), "hello world\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-m", "initial"]);
}

struct RecordingChildBackend {
    kind: BackendKind,
    seen_roots: Mutex<Vec<PathBuf>>,
    seen_bridge: Mutex<Vec<bool>>,
    write_file_name: Option<String>,
}

impl RecordingChildBackend {
    fn new(kind: BackendKind, write_file_name: Option<&str>) -> Self {
        Self {
            kind,
            seen_roots: Mutex::new(Vec::new()),
            seen_bridge: Mutex::new(Vec::new()),
            write_file_name: write_file_name.map(str::to_string),
        }
    }
}

impl AgentBackend for RecordingChildBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let write_name = self.write_file_name.clone();
        Box::pin(async move {
            self.seen_roots
                .lock()
                .expect("roots")
                .push(req.workspace_root.clone());
            self.seen_bridge
                .lock()
                .expect("bridge")
                .push(req.bridge_endpoint.is_some());
            if let Some(name) = write_name {
                std::fs::write(req.workspace_root.join(name), "child edit\n")
                    .expect("write child file");
            }
            let _ = event_tx
                .send(BackendEvent::TokenDelta("child summary ok".to_string()))
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

struct HangingChildBackend {
    started: Arc<Notify>,
    captured_agent_id: Arc<Mutex<Option<String>>>,
    registry: Arc<CapabilityRegistry>,
}

impl AgentBackend for HangingChildBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Echo
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        _event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let started = Arc::clone(&self.started);
        let captured = Arc::clone(&self.captured_agent_id);
        let registry = Arc::clone(&self.registry);
        Box::pin(async move {
            if let Some(ep) = req.bridge_endpoint.as_ref()
                && let Some(cap) = registry.verify(&ep.bearer_token)
            {
                *captured.lock().expect("captured") = Some(cap.agent_id);
            }
            started.notify_one();
            cancel.cancelled().await;
            Err(AgentError::Cancelled)
        })
    }
}

fn setup_store(tmp: &TempDir) -> (Arc<EventStore>, String, PathBuf) {
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);
    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("open db"));
    let session = store
        .create_session_with_options(
            &repo.to_string_lossy(),
            Some("parent"),
            BackendKind::Echo,
            None,
            AutonomyMode::AutoWorkspace,
        )
        .expect("create session");
    (store, session.id, repo)
}

#[tokio::test]
async fn read_only_child_shares_workspace_while_writing_child_gets_isolated_worktree() {
    let tmp = TempDir::new().expect("tempdir");
    let (store, session_id, repo) = setup_store(&tmp);
    let config = ZealConfig::default();
    let registry = Arc::new(CapabilityRegistry::new());
    let backend = Arc::new(RecordingChildBackend::new(
        BackendKind::Echo,
        Some("child.txt"),
    ));
    let mut backends = BackendRegistry::new();
    backends.register(backend.clone());
    let (tx, mut rx) = tokio::sync::broadcast::channel::<EventEnvelope>(64);

    let orchestrator = Orchestrator::new(
        Arc::clone(&store),
        Arc::new(backends),
        Arc::clone(&registry),
        tmp.path().join("state"),
        config.sandbox.clone(),
        config.checkpoints.git_binary.clone(),
        tx,
    );

    let parent_cap = AgentCapability {
        agent_id: "parent-root".to_string(),
        session_id: session_id.clone(),
        workspace_root: repo.clone(),
        worktree_path: None,
        autonomy_mode: AutonomyMode::AutoWorkspace,
        depth: 0,
        max_depth: 3,
        enabled_plugins: HashSet::new(),
    };

    // 1. Read-only child shares primary workspace and has no worktree_id.
    let ro_backend = Arc::new(RecordingChildBackend::new(BackendKind::Echo, None));
    let mut ro_backends = BackendRegistry::new();
    ro_backends.register(ro_backend.clone());
    let (tx_ro, mut rx_ro) = tokio::sync::broadcast::channel::<EventEnvelope>(64);
    let ro_orch = Orchestrator::new(
        Arc::clone(&store),
        Arc::new(ro_backends),
        Arc::clone(&registry),
        tmp.path().join("state"),
        config.sandbox.clone(),
        config.checkpoints.git_binary.clone(),
        tx_ro,
    );
    let ro_result = ro_orch
        .spawn_child(
            DelegationRequest {
                parent_session_id: session_id.clone(),
                parent_agent_id: Some("parent-root".to_string()),
                prompt: "inspect code".to_string(),
                backend: BackendKind::Echo,
                model: None,
                acp_agent: None,
                read_only: true,
            },
            &parent_cap,
            None,
            &CancellationToken::new(),
        )
        .await
        .expect("read-only child");
    assert!(ro_result.worktree_id.is_none());
    assert_eq!(ro_result.summary, "child summary ok");
    assert_eq!(ro_backend.seen_roots.lock().expect("roots")[0], repo);

    let mut saw_ro_event = false;
    while let Ok(env) = rx_ro.try_recv() {
        if let ServerEvent::SubagentUpdated { agent } = env.event
            && agent.agent_id == ro_result.agent_id
        {
            saw_ro_event = true;
        }
    }
    assert!(
        saw_ro_event,
        "expected SubagentUpdated event for read-only child"
    );

    // 2. Writing child gets an isolated worktree under .zeal/worktrees/ and primary checkout is untouched.
    let rw_result = orchestrator
        .spawn_child(
            DelegationRequest {
                parent_session_id: session_id.clone(),
                parent_agent_id: Some("parent-root".to_string()),
                prompt: "write child.txt".to_string(),
                backend: BackendKind::Echo,
                model: None,
                acp_agent: None,
                read_only: false,
            },
            &parent_cap,
            None,
            &CancellationToken::new(),
        )
        .await
        .expect("writing child");
    let wt_id = rw_result.worktree_id.clone().expect("worktree id");
    assert!(rw_result.branch.is_some());
    assert!(
        !repo.join("child.txt").exists(),
        "primary checkout must remain untouched"
    );

    let child_root = backend.seen_roots.lock().expect("roots")[0].clone();
    assert_ne!(child_root, repo);
    assert!(child_root.join("child.txt").exists());
    assert!(
        child_root
            .to_string_lossy()
            .replace('\\', "/")
            .contains(".zeal/worktrees/"),
        "expected worktree under .zeal/worktrees/, got {child_root:?}"
    );

    // SQLite agents row must record worktree_path and branch_name.
    let agents = store
        .list_agents_for_session(&session_id)
        .expect("list agents");
    let rw_row = agents
        .iter()
        .find(|a| a.id == rw_result.agent_id)
        .expect("rw agent row");
    assert!(rw_row.worktree_path.is_some());
    assert_eq!(rw_row.branch_name, rw_result.branch);
    assert_eq!(rw_row.status, "completed");

    let mut saw_rw_event = false;
    while let Ok(env) = rx.try_recv() {
        if let ServerEvent::SubagentUpdated { agent } = env.event
            && agent.agent_id == rw_result.agent_id
            && agent.worktree_id.as_deref() == Some(wt_id.as_str())
        {
            saw_rw_event = true;
        }
    }
    assert!(
        saw_rw_event,
        "expected SubagentUpdated event for writing child"
    );
}

#[tokio::test]
async fn parent_cancel_propagates_to_active_child_and_revokes_bridge_token() {
    let tmp = TempDir::new().expect("tempdir");
    let (store, session_id, repo) = setup_store(&tmp);
    let config = ZealConfig::default();
    let registry = Arc::new(CapabilityRegistry::new());
    let started = Arc::new(Notify::new());
    let captured_agent_id = Arc::new(Mutex::new(None));

    let hanging = Arc::new(HangingChildBackend {
        started: Arc::clone(&started),
        captured_agent_id: Arc::clone(&captured_agent_id),
        registry: Arc::clone(&registry),
    });
    let mut backends = BackendRegistry::new();
    backends.register(hanging);
    let (tx, _rx) = tokio::sync::broadcast::channel::<EventEnvelope>(64);

    let orchestrator = Arc::new(Orchestrator::new(
        Arc::clone(&store),
        Arc::new(backends),
        Arc::clone(&registry),
        tmp.path().join("state"),
        config.sandbox.clone(),
        config.checkpoints.git_binary.clone(),
        tx,
    ));

    let parent_cap = AgentCapability {
        agent_id: "parent-root".to_string(),
        session_id: session_id.clone(),
        workspace_root: repo,
        worktree_path: None,
        autonomy_mode: AutonomyMode::Supervised,
        depth: 0,
        max_depth: 3,
        enabled_plugins: HashSet::new(),
    };
    let parent_cancel = CancellationToken::new();
    let orch_clone = Arc::clone(&orchestrator);
    let child_cancel = parent_cancel.clone();

    let handle = tokio::spawn(async move {
        orch_clone
            .spawn_child(
                DelegationRequest {
                    parent_session_id: session_id,
                    parent_agent_id: Some("parent-root".to_string()),
                    prompt: "wait forever".to_string(),
                    backend: BackendKind::Echo,
                    model: None,
                    acp_agent: None,
                    read_only: true,
                },
                &parent_cap,
                Some("http://127.0.0.1:1/mcp".to_string()),
                &child_cancel,
            )
            .await
    });

    started.notified().await;
    let agent_id = captured_agent_id
        .lock()
        .expect("captured")
        .clone()
        .expect("child agent id captured via bridge token");
    assert!(
        registry.is_active(&agent_id),
        "child bridge token must be active while child runs"
    );

    parent_cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("child cancelled promptly")
        .expect("join ok");
    assert!(res.is_err(), "cancelled child must return Err");
    assert!(
        !registry.is_active(&agent_id),
        "child bridge token must be revoked immediately on cancel"
    );
}

#[tokio::test]
async fn plan_parent_cannot_delegate_writing_child() {
    let tmp = TempDir::new().expect("tempdir");
    let (store, session_id, repo) = setup_store(&tmp);
    let config = ZealConfig::default();
    let registry = Arc::new(CapabilityRegistry::new());
    let mut backends = BackendRegistry::new();
    backends.register(Arc::new(RecordingChildBackend::new(
        BackendKind::Echo,
        Some("should_not_exist.txt"),
    )));
    let (tx, _rx) = tokio::sync::broadcast::channel::<EventEnvelope>(64);

    let orchestrator = Orchestrator::new(
        Arc::clone(&store),
        Arc::new(backends),
        Arc::clone(&registry),
        tmp.path().join("state"),
        config.sandbox.clone(),
        config.checkpoints.git_binary.clone(),
        tx,
    );

    let plan_parent = AgentCapability {
        agent_id: "parent-plan".to_string(),
        session_id: session_id.clone(),
        workspace_root: repo.clone(),
        worktree_path: None,
        autonomy_mode: AutonomyMode::Plan,
        depth: 0,
        max_depth: 3,
        enabled_plugins: HashSet::new(),
    };

    let res = orchestrator
        .spawn_child(
            DelegationRequest {
                parent_session_id: session_id,
                parent_agent_id: Some("parent-plan".to_string()),
                prompt: "try to edit".to_string(),
                backend: BackendKind::Echo,
                model: None,
                acp_agent: None,
                read_only: false,
            },
            &plan_parent,
            None,
            &CancellationToken::new(),
        )
        .await;
    assert!(res.is_err(), "Plan parent must not spawn writing child");
    assert!(!repo.join("should_not_exist.txt").exists());
}
