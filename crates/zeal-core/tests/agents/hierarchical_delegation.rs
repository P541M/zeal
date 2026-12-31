use super::git_support as git;

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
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
use zeal_core::{BackendRegistry, EventStore, LiveConfig, ZealConfig};
use zeal_protocol::{AutonomyMode, BackendKind, ClientCommand, EventEnvelope, ServerEvent};

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        git::run_git(dir, args);
    };
    run(&["init", "-b", "main"]);
    // A watcher per repository, which some systems start by default, can block Git.
    run(&["config", "core.fsmonitor", "false"]);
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
        on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let write_name = self.write_file_name.clone();
        Box::pin(async move {
            on_permission(zeal_agents::BackendPermissionQuery {
                request_id: "child-read".into(),
                tool_name: "read_file".into(),
                input: serde_json::json!({"path":"README.md"}),
            })
            .await;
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

    let worktree_root = TempDir::new().expect("worktree root");
    let orchestrator = Orchestrator::new(
        Arc::clone(&store),
        Arc::new(backends),
        Arc::clone(&registry),
        tmp.path().join("state"),
        config.sandbox.clone(),
        config.checkpoints.git_binary.clone(),
        tx,
    )
    .with_live_config(LiveConfig::new({
        let mut config = config.clone();
        config.worktrees.root = Some(worktree_root.path().to_path_buf());
        config
    }));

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
    )
    .with_broker(Arc::new(zeal_core::PermissionBroker::new(
        config.permissions.clone(),
        tmp.path().join("state"),
    )));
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
    let rows = store.list_permission_audit(&session_id).unwrap();
    assert!(
        rows.iter()
            .any(|row| row.agent_id.as_ref() == Some(&ro_result.agent_id)
                && row.decision == zeal_protocol::PermissionDecision::AllowOnce)
    );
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

    // 2. Writing child gets an isolated worktree under the chosen folder and primary checkout is
    // untouched.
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
        std::fs::canonicalize(&child_root)
            .expect("child root")
            .starts_with(std::fs::canonicalize(worktree_root.path()).expect("root")),
        "expected worktree under the chosen folder, got {child_root:?}"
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
    assert_eq!(rw_row.status, zeal_protocol::SubagentStatus::Completed);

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

struct SessionTrackingChildBackend {
    seen_ext_ids: Arc<Mutex<Vec<Option<String>>>>,
    seen_roots: Arc<Mutex<Vec<PathBuf>>>,
}

impl AgentBackend for SessionTrackingChildBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Echo
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let seen_ext = Arc::clone(&self.seen_ext_ids);
        let seen_roots = Arc::clone(&self.seen_roots);
        Box::pin(async move {
            seen_ext
                .lock()
                .expect("ext")
                .push(req.external_session_id.clone());
            seen_roots
                .lock()
                .expect("roots")
                .push(req.workspace_root.clone());
            let _ = event_tx
                .send(BackendEvent::ExternalSessionId(
                    "child-ext-sess-42".to_string(),
                ))
                .await;
            let _ = event_tx
                .send(BackendEvent::TokenDelta(format!("echo: {}", req.prompt)))
                .await;
            let _ = event_tx
                .send(BackendEvent::UsageUpdated {
                    input_tokens: Some(100),
                    cached_tokens: None,
                    output_tokens: Some(10),
                    cost_micros: Some(5),
                    context_window_tokens: None,
                })
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn message_child_reuses_worktree_and_external_session_and_rejects_cross_session_or_escalation()
 {
    let tmp = TempDir::new().expect("tempdir");
    let (store, session_id, repo) = setup_store(&tmp);
    let other_session = store
        .create_session_with_options(
            &repo.to_string_lossy(),
            Some("other"),
            BackendKind::Echo,
            None,
            AutonomyMode::AutoWorkspace,
        )
        .expect("other session");
    let config = ZealConfig::default();
    let registry = Arc::new(CapabilityRegistry::new());
    let seen_ext_ids = Arc::new(Mutex::new(Vec::new()));
    let seen_roots = Arc::new(Mutex::new(Vec::new()));
    let mut backends = BackendRegistry::new();
    backends.register(Arc::new(SessionTrackingChildBackend {
        seen_ext_ids: Arc::clone(&seen_ext_ids),
        seen_roots: Arc::clone(&seen_roots),
    }));
    let (tx, _rx) = tokio::sync::broadcast::channel::<EventEnvelope>(64);
    let orch = Orchestrator::new(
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

    let spawned = orch
        .spawn_child(
            DelegationRequest {
                parent_session_id: session_id.clone(),
                parent_agent_id: Some("parent-root".to_string()),
                prompt: "step 1".to_string(),
                backend: BackendKind::Echo,
                model: Some("small".to_string()),
                acp_agent: None,
                read_only: false,
            },
            &parent_cap,
            None,
            &CancellationToken::new(),
        )
        .await
        .expect("spawn child");

    let persisted = store.get_agent(&spawned.agent_id).expect("get_agent");
    assert_eq!(
        persisted.external_session_id.as_deref(),
        Some("child-ext-sess-42")
    );

    // Follow-up from owning session succeeds and reuses worktree + external_session_id.
    let followup = orch
        .message_child(
            &spawned.agent_id,
            "step 2",
            &parent_cap,
            None,
            &CancellationToken::new(),
        )
        .await
        .expect("message_child ok");
    assert_eq!(followup.agent_id, spawned.agent_id);
    assert_eq!(followup.summary, "echo: step 2");
    {
        let exts = seen_ext_ids.lock().expect("ext");
        assert_eq!(exts.len(), 2);
        assert_eq!(exts[0], None);
        assert_eq!(exts[1].as_deref(), Some("child-ext-sess-42"));
        let roots = seen_roots.lock().expect("roots");
        assert_eq!(roots[0], roots[1]);
    }

    // Both turns are in the ledger, under the model that was chosen at the start.
    let usage = store.usage_totals(Some(&session_id), 0).expect("usage");
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!(usage[0].model.as_deref(), Some("small"));
    assert_eq!((usage[0].turns, usage[0].incomplete_turns), (2, 0));
    assert_eq!(usage[0].input_tokens, Some(200));
    assert_eq!(usage[0].cost_micros, Some(10));

    // Cross-session caller must be rejected.
    let other_cap = AgentCapability {
        session_id: other_session.id,
        ..parent_cap.clone()
    };
    assert!(
        orch.message_child(
            &spawned.agent_id,
            "hijack",
            &other_cap,
            None,
            &CancellationToken::new(),
        )
        .await
        .is_err(),
        "cross-session message_child must fail"
    );

    // Plan-mode caller must NOT message a writing child (monotonic attenuation).
    let plan_cap = AgentCapability {
        autonomy_mode: AutonomyMode::Plan,
        ..parent_cap
    };
    assert!(
        orch.message_child(
            &spawned.agent_id,
            "escalate",
            &plan_cap,
            None,
            &CancellationToken::new(),
        )
        .await
        .is_err(),
        "Plan caller must not message a writing child"
    );
}

#[tokio::test]
async fn a_follow_up_goes_to_the_acp_agent_that_was_spawned() {
    let tmp = TempDir::new().expect("tempdir");
    let (store, session_id, repo) = setup_store(&tmp);
    // Neither program exists, so the error tells which agent was to be started.
    let config = |default_agent: &str| {
        let mut config = ZealConfig::default();
        config.acp.default_agent = default_agent.to_string();
        for name in ["first", "second"] {
            let entry = zeal_core::config::AcpAgentEntry {
                command: format!("zeal-missing-{name}"),
                args: Vec::new(),
                env: Default::default(),
            };
            config.acp.agents.insert(name.to_string(), entry);
        }
        config
    };
    let orchestrator = |config: ZealConfig| {
        Orchestrator::new(
            Arc::clone(&store),
            Arc::new(BackendRegistry::new()),
            Arc::new(CapabilityRegistry::new()),
            tmp.path().join("state"),
            config.sandbox.clone(),
            None,
            tokio::sync::broadcast::channel(64).0,
        )
        .with_live_config(config.into())
    };
    let parent_cap = AgentCapability {
        agent_id: "parent-root".to_string(),
        session_id: session_id.clone(),
        workspace_root: repo,
        worktree_path: None,
        autonomy_mode: AutonomyMode::AutoWorkspace,
        depth: 0,
        max_depth: 3,
        enabled_plugins: HashSet::new(),
    };

    // One agent is named, and one is the default at the time.
    let before = orchestrator(config("first"));
    for acp_agent in [Some("second".to_string()), None] {
        let request = DelegationRequest {
            parent_session_id: session_id.clone(),
            parent_agent_id: None,
            prompt: "start".to_string(),
            backend: BackendKind::Acp,
            model: None,
            acp_agent,
            read_only: true,
        };
        before
            .spawn_child(request, &parent_cap, None, &CancellationToken::new())
            .await
            .expect_err("no such program");
    }
    let agents = store.list_agents_for_session(&session_id).expect("agents");
    let mut names: Vec<_> = agents.iter().filter_map(|a| a.acp_agent.clone()).collect();
    names.sort();
    assert_eq!(names, ["first", "second"]);

    let after = orchestrator(config("second"));
    for agent in agents {
        let error = after
            .message_child(
                &agent.id,
                "go on",
                &parent_cap,
                None,
                &CancellationToken::new(),
            )
            .await
            .expect_err("no such program")
            .to_string();
        assert!(error.contains(&agent.acp_agent.expect("name")), "{error}");
    }
}

#[tokio::test]
async fn bridge_repo_map_respects_protected_globs_and_lsp_rejects_traversal() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use zeal_core::{CommandOutcome, CoreEngine};

    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("src");
    init_git_repo(&repo);
    std::fs::write(
        repo.join("src/public_mod.rs"),
        "pub fn public_symbol() {}\n",
    )
    .expect("pub");
    std::fs::write(
        repo.join("src/secret_mod.rs"),
        "pub fn secret_symbol() {}\n",
    )
    .expect("sec");

    let mut cfg = ZealConfig::default();
    cfg.permissions.extra_protected_globs = vec!["secret_mod.rs".to_string()];

    struct BridgeProbeBackend {
        bridge_url: Arc<Mutex<Option<(String, String)>>>,
        ready: Arc<Notify>,
        done: Arc<Notify>,
    }
    impl AgentBackend for BridgeProbeBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Codex
        }
        fn run_turn<'a>(
            &'a self,
            req: BackendTurnRequest,
            event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            _cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            let slot = Arc::clone(&self.bridge_url);
            let ready = Arc::clone(&self.ready);
            let done = Arc::clone(&self.done);
            Box::pin(async move {
                if let Some(ep) = req.bridge_endpoint {
                    *slot.lock().expect("slot") = Some((ep.url, ep.bearer_token));
                }
                ready.notify_one();
                done.notified().await;
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let bridge_slot = Arc::new(Mutex::new(None));
    let ready = Arc::new(Notify::new());
    let done = Arc::new(Notify::new());
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(BridgeProbeBackend {
        bridge_url: Arc::clone(&bridge_slot),
        ready: Arc::clone(&ready),
        done: Arc::clone(&done),
    }));

    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = CoreEngine::with_shared_store(
        store,
        cfg,
        tmp.path().join("state"),
        reg,
        BackendKind::Codex,
    )
    .with_code_intel();

    let CommandOutcome::Accepted {
        session_id: Some(sid),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: repo.to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Codex),
                model: None,
                autonomy_mode: Some(AutonomyMode::AutoWorkspace),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    else {
        panic!("expected session");
    };
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid,
                content: "probe".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    ready.notified().await;
    let (url, token) = bridge_slot
        .lock()
        .expect("slot")
        .clone()
        .expect("bridge endpoint injected");

    async fn call_bridge(url: &str, token: &str, name: &str, args: serde_json::Value) -> String {
        let addr = url
            .strip_prefix("http://")
            .and_then(|r| r.split('/').next())
            .expect("addr");
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        })
        .to_string();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut s = TcpStream::connect(addr).await.expect("connect");
        s.write_all(req.as_bytes()).await.expect("write");
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.expect("read");
        resp.split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default()
    }

    // 1. zeal_repo_map must include public_symbol and exclude protected glob `secret_mod.rs`.
    let map_resp = call_bridge(&url, &token, "zeal_repo_map", serde_json::json!({})).await;
    assert!(
        map_resp.contains("public_symbol"),
        "expected public_symbol in zeal_repo_map: {map_resp}"
    );
    assert!(
        !map_resp.contains("secret_symbol"),
        "protected secret_mod.rs leaked into zeal_repo_map: {map_resp}"
    );

    // 2. zeal_lsp_diagnostics on restricted workspace returns notice safely.
    let lsp_resp = call_bridge(
        &url,
        &token,
        "zeal_lsp_diagnostics",
        serde_json::json!({ "path": "../outside.rs" }),
    )
    .await;
    assert!(
        lsp_resp.contains("restricted") || lsp_resp.contains("isError"),
        "expected restricted notice or rejection, got {lsp_resp}"
    );

    done.notify_one();
    engine.shutdown().await;
}

#[tokio::test]
async fn subagent_persists_progress_supports_targeted_cancel_and_recovers_on_restart() {
    use tokio::sync::Notify;
    use zeal_core::store::AgentRecord;
    use zeal_core::{CommandOutcome, CoreEngine};
    use zeal_protocol::{PlanEntry, PlanEntryStatus, SubagentStatus};

    struct ProgressCancelBackend {
        started: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl AgentBackend for ProgressCancelBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Codex
        }
        fn run_turn<'a>(
            &'a self,
            req: BackendTurnRequest,
            event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);
            Box::pin(async move {
                let _ = event_tx
                    .send(BackendEvent::PlanUpdated {
                        explanation: Some("Child checklist".to_string()),
                        entries: vec![PlanEntry {
                            content: "Inspect code".to_string(),
                            status: PlanEntryStatus::InProgress,
                            active_form: None,
                        }],
                    })
                    .await;
                let _ = event_tx
                    .send(BackendEvent::ToolCallStarted {
                        call_id: "c1".to_string(),
                        tool_name: "read_file".to_string(),
                        input_summary: "src/lib.rs".to_string(),
                        target: Some("src/lib.rs".to_string()),
                        detail: None,
                    })
                    .await;
                let _ = event_tx
                    .send(BackendEvent::ToolCallCompleted {
                        call_id: "c1".to_string(),
                        is_error: false,
                        summary: "Read 20 lines".to_string(),
                        status: zeal_protocol::ToolCallStatus::Completed,
                        output: None,
                        total_output_bytes: None,
                        truncated: false,
                    })
                    .await;
                if req.prompt.contains("hang-child") {
                    started.notify_one();
                    tokio::select! {
                        () = cancel.cancelled() => return Err(AgentError::Cancelled),
                        () = release.notified() => {}
                    }
                }
                let _ = event_tx
                    .send(BackendEvent::TokenDelta("Completed child work".to_string()))
                    .await;
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let tmp = TempDir::new().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let db_path = tmp.path().join("zeal.db");

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(ProgressCancelBackend {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    }));

    let store = Arc::new(EventStore::open(&db_path).expect("db"));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        tmp.path().join("state"),
        reg,
        BackendKind::Codex,
    );
    let mut rx = engine.subscribe_broadcast();

    let CommandOutcome::Accepted {
        session_id: Some(sid),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: repo.to_string_lossy().into_owned(),
                title: Some("delegation".to_string()),
                backend: Some(BackendKind::Codex),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    else {
        panic!("expected session");
    };

    // 1. Spawn a hanging child and a fast sibling child; cancel only the hanging one.
    engine
        .handle_command(
            ClientCommand::SpawnAgent {
                session_id: sid.clone(),
                prompt: "hang-child with sk-ant-api03-secretvalue1234567890".to_string(),
                backend: BackendKind::Codex,
                model: Some("o4-mini".to_string()),
                acp_agent: None,
                read_only: true,
            },
            true,
        )
        .await
        .expect("spawn hang");
    started.notified().await;

    let hang_id = store
        .list_agents_for_session(&sid)
        .expect("list")
        .into_iter()
        .find(|a| a.prompt.contains("hang-child"))
        .expect("hang row")
        .id;

    engine
        .handle_command(
            ClientCommand::SpawnAgent {
                session_id: sid.clone(),
                prompt: "fast-child task".to_string(),
                backend: BackendKind::Codex,
                model: Some("o4-mini".to_string()),
                acp_agent: None,
                read_only: true,
            },
            true,
        )
        .await
        .expect("spawn fast");

    engine
        .handle_command(
            ClientCommand::CancelAgent {
                session_id: sid.clone(),
                agent_id: hang_id.clone(),
            },
            true,
        )
        .await
        .expect("cancel target");

    // Wait for both terminal SubagentUpdated events.
    let mut saw_cancelled = false;
    let mut saw_completed = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(saw_cancelled && saw_completed) {
            if let Ok(env) = rx.recv().await
                && let ServerEvent::SubagentUpdated { agent } = env.event
            {
                if agent.agent_id == hang_id && agent.status == SubagentStatus::Cancelled {
                    saw_cancelled = true;
                } else if agent.prompt.contains("fast-child")
                    && agent.status == SubagentStatus::Completed
                {
                    saw_completed = true;
                }
            }
        }
    })
    .await
    .expect("terminal subagent events");

    // 2. Query via ListSubagents and verify persisted redacted prompt, plan, activity, summary.
    let CommandOutcome::Direct(ServerEvent::SubagentList { agents, .. }) = engine
        .handle_command(
            ClientCommand::ListSubagents {
                session_id: Some(sid.clone()),
            },
            true,
        )
        .await
        .expect("list subagents")
    else {
        panic!("expected SubagentList");
    };
    let hang = agents.iter().find(|a| a.agent_id == hang_id).expect("hang");
    assert_eq!(hang.status, SubagentStatus::Cancelled);
    assert!(!hang.prompt.contains("secretvalue1234567890"));
    assert_eq!(hang.plan.len(), 1);
    assert_eq!(hang.recent_activity.len(), 1);
    assert!(hang.finished_at.is_some());

    let fast = agents
        .iter()
        .find(|a| a.prompt.contains("fast-child"))
        .expect("fast");
    assert_eq!(fast.status, SubagentStatus::Completed);
    assert_eq!(fast.summary.as_deref(), Some("Completed child work"));
    assert_eq!(fast.plan.len(), 1);
    assert_eq!(fast.recent_activity.len(), 1);

    // 3. Seed a stuck running agent and verify restart recovery marks it Failed.
    store
        .insert_agent(&AgentRecord {
            account: None,
            id: "ag-stuck".to_string(),
            session_id: sid.clone(),
            parent_agent_id: None,
            backend: BackendKind::Codex,
            model: None,
            acp_agent: None,
            external_session_id: None,
            worktree_id: None,
            worktree_path: None,
            branch_name: None,
            autonomy_mode: AutonomyMode::Plan,
            status: SubagentStatus::Running,
            prompt: "crashed mid-flight".to_string(),
            summary: None,
            error: None,
            diff_stat: None,
            plan: Vec::new(),
            recent_activity: Vec::new(),
            rate_limited_until: None,
            created_at: 100,
            finished_at: None,
        })
        .expect("seed stuck");

    engine.shutdown().await;

    let reopened_store = Arc::new(EventStore::open(&db_path).expect("reopen"));
    let reopened = CoreEngine::with_shared_store(
        reopened_store,
        ZealConfig::default(),
        tmp.path().join("state"),
        BackendRegistry::new(),
        BackendKind::Codex,
    );
    reopened.start_task_queue().await;

    let CommandOutcome::Direct(ServerEvent::SubagentList { agents, .. }) = reopened
        .handle_command(
            ClientCommand::ListSubagents {
                session_id: Some(sid.clone()),
            },
            true,
        )
        .await
        .expect("list after restart")
    else {
        panic!("expected SubagentList");
    };
    let stuck = agents
        .iter()
        .find(|a| a.agent_id == "ag-stuck")
        .expect("stuck");
    assert_eq!(stuck.status, SubagentStatus::Failed);
    assert_eq!(
        stuck.error.as_deref(),
        Some("interrupted by daemon restart")
    );
    assert!(stuck.finished_at.is_some());
    reopened.shutdown().await;
}

#[tokio::test]
async fn a_turned_off_provider_gets_no_new_child_but_an_existing_one_still_answers() {
    let tmp = TempDir::new().expect("tempdir");
    let (store, session_id, repo) = setup_store(&tmp);
    let orchestrator = |config: ZealConfig| {
        let mut backends = BackendRegistry::new();
        backends.register(Arc::new(RecordingChildBackend::new(
            BackendKind::Codex,
            None,
        )));
        Orchestrator::new(
            Arc::clone(&store),
            Arc::new(backends),
            Arc::new(CapabilityRegistry::new()),
            tmp.path().join("state"),
            config.sandbox.clone(),
            config.checkpoints.git_binary.clone(),
            tokio::sync::broadcast::channel::<EventEnvelope>(64).0,
        )
        .with_live_config(zeal_core::LiveConfig::new(config))
    };
    let mut off = ZealConfig::default();
    off.providers.disabled = vec![zeal_core::ProviderId::Codex];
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
    let request = DelegationRequest {
        parent_session_id: session_id.clone(),
        parent_agent_id: Some("parent-root".to_string()),
        prompt: "step".to_string(),
        backend: BackendKind::Codex,
        model: None,
        acp_agent: None,
        read_only: false,
    };
    let cancel = CancellationToken::new();

    let refused = orchestrator(off.clone())
        .spawn_child(request.clone(), &parent_cap, None, &cancel)
        .await
        .expect_err("new child");
    assert!(refused.to_string().contains("turned off"), "{refused}");
    assert!(!repo.join(".zeal").join("worktrees").exists());

    let child = orchestrator(ZealConfig::default())
        .spawn_child(request, &parent_cap, None, &cancel)
        .await
        .expect("spawn while on");
    orchestrator(off)
        .message_child(&child.agent_id, "more", &parent_cap, None, &cancel)
        .await
        .expect("an existing child keeps working");
}
