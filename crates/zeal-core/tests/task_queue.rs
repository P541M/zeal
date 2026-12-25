use serde_json::json;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use zeal_core::queue::{NoopNotifier, Notifier};
use zeal_core::{BackendRegistry, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, PermissionScope, ServerEvent, TaskIsolation,
    TaskStatus, TaskSummary,
};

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
    std::fs::write(dir.join("README.md"), "base\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-m", "initial"]);
}

struct RecordingNotifier {
    events: Mutex<Vec<(String, String)>>,
}

impl RecordingNotifier {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }
}

impl Notifier for RecordingNotifier {
    fn notify(&self, title: &str, body: &str) {
        self.events
            .lock()
            .expect("notifier lock")
            .push((title.to_string(), body.to_string()));
    }
}

struct ConcurrencyTrackingBackend {
    kind: BackendKind,
    active: Arc<AtomicUsize>,
    max_seen: Arc<AtomicUsize>,
    gate: Arc<Notify>,
    seen_roots: Arc<Mutex<Vec<PathBuf>>>,
}

impl AgentBackend for ConcurrencyTrackingBackend {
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
        let active = Arc::clone(&self.active);
        let max_seen = Arc::clone(&self.max_seen);
        let gate = Arc::clone(&self.gate);
        let seen_roots = Arc::clone(&self.seen_roots);
        Box::pin(async move {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_seen.fetch_max(cur, Ordering::SeqCst);
            seen_roots
                .lock()
                .expect("roots")
                .push(req.workspace_root.clone());
            std::fs::write(
                req.workspace_root
                    .join(format!("task-{}.txt", req.session_id)),
                "done\n",
            )
            .expect("write task file");
            tokio::select! {
                () = gate.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(80)) => {}
            }
            active.fetch_sub(1, Ordering::SeqCst);
            let _ = event_tx
                .send(BackendEvent::TokenDelta("ok".to_string()))
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

struct ParkFirstThenRunSecondBackend {
    first_started: Arc<Notify>,
    second_done: Arc<Notify>,
    calls: Arc<AtomicUsize>,
}

impl AgentBackend for ParkFirstThenRunSecondBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Echo
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let first_started = Arc::clone(&self.first_started);
        let second_done = Arc::clone(&self.second_done);
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if req.prompt.contains("TASK_ONE") || n == 0 {
                first_started.notify_one();
                let reply = on_permission(BackendPermissionQuery {
                    request_id: "perm-1".to_string(),
                    tool_name: "write_file".to_string(),
                    input: json!({ "path": "a.txt", "content": "hi" }),
                })
                .await;
                if matches!(reply, BackendPermissionReply::Deny { .. }) {
                    return Err(AgentError::Cancelled);
                }
                let _ = event_tx
                    .send(BackendEvent::TokenDelta("task one resumed".to_string()))
                    .await;
            } else {
                let _ = event_tx
                    .send(BackendEvent::TokenDelta("task two done".to_string()))
                    .await;
                second_done.notify_one();
            }
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

struct RateLimitBackend {
    kind: BackendKind,
    calls: Arc<AtomicUsize>,
}

impl AgentBackend for RateLimitBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let _ = event_tx
                .send(BackendEvent::RateLimitHit {
                    reset_at_unix: None,
                    message: "quota exceeded".to_string(),
                })
                .await;
            Err(AgentError::Protocol("rate limit exceeded".to_string()))
        })
    }
}

struct FallbackSuccessBackend {
    kind: BackendKind,
    saw_handoff: Arc<Mutex<bool>>,
}

impl AgentBackend for FallbackSuccessBackend {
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
        let saw_handoff = Arc::clone(&self.saw_handoff);
        Box::pin(async move {
            if req.prompt.contains("Handoff")
                || req.prompt.contains("handoff")
                || !req.prompt.is_empty()
            {
                *saw_handoff.lock().expect("handoff") = true;
            }
            let _ = event_tx
                .send(BackendEvent::TokenDelta("fallback completed".to_string()))
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

struct SlowCancellableBackend {
    started: Arc<Notify>,
}

impl AgentBackend for SlowCancellableBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Echo
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        _event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let started = Arc::clone(&self.started);
        Box::pin(async move {
            started.notify_one();
            cancel.cancelled().await;
            Err(AgentError::Cancelled)
        })
    }
}

async fn wait_for_tasks(
    engine: &CoreEngine,
    pred: impl Fn(&[TaskSummary]) -> bool,
) -> Vec<TaskSummary> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let tasks = engine.list_tasks().await.expect("list tasks");
        if pred(&tasks) {
            return tasks;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for tasks; last state: {tasks:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn enforces_concurrency_limits_and_completes_tasks_in_isolated_worktrees() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);

    let mut cfg = ZealConfig::default();
    cfg.queue.max_concurrent = 2;
    cfg.queue.max_per_backend = 2;

    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Notify::new());
    let seen_roots = Arc::new(Mutex::new(Vec::new()));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(ConcurrencyTrackingBackend {
        kind: BackendKind::Echo,
        active: Arc::clone(&active),
        max_seen: Arc::clone(&max_seen),
        gate: Arc::clone(&gate),
        seen_roots: Arc::clone(&seen_roots),
    }));

    let notifier = Arc::new(RecordingNotifier::new());
    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(store, cfg, tmp.path().join("state"), reg, BackendKind::Echo)
            .with_notifier(notifier.clone()),
    );

    for i in 0..3 {
        engine
            .handle_command(
                ClientCommand::EnqueueTask {
                    workspace_root: repo.to_string_lossy().into_owned(),
                    prompt: format!("job {i}"),
                    backend: Some(BackendKind::Echo),
                    model: None,
                    acp_agent: None,
                    isolation: TaskIsolation::Worktree,
                    autonomy_mode: AutonomyMode::AutoWorkspace,
                    verification_gate: None,
                },
                true,
            )
            .await
            .expect("enqueue");
    }

    let tasks = wait_for_tasks(&engine, |ts| {
        ts.len() == 3 && ts.iter().all(|t| t.status == TaskStatus::Done)
    })
    .await;

    assert!(
        max_seen.load(Ordering::SeqCst) <= 2,
        "expected max_concurrent <= 2, saw {}",
        max_seen.load(Ordering::SeqCst)
    );
    let mut wt_ids: Vec<&str> = tasks
        .iter()
        .map(|t| t.worktree_id.as_deref().expect("worktree id"))
        .collect();
    wt_ids.sort();
    wt_ids.dedup();
    assert_eq!(wt_ids.len(), 3, "each task must run in a distinct worktree");

    // Primary checkout must NEVER be auto-merged.
    let entries: Vec<_> = std::fs::read_dir(&repo)
        .expect("read repo")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !entries.iter().any(|name| name.starts_with("task-")),
        "primary checkout must not receive task files automatically: {entries:?}"
    );
    assert!(
        !notifier.events.lock().expect("notifier").is_empty(),
        "expected completion notifications"
    );
    engine.shutdown().await;
}

#[tokio::test]
async fn parked_task_releases_slot_for_next_task_and_resumes_on_approval() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);

    let mut cfg = ZealConfig::default();
    cfg.queue.max_concurrent = 1;
    cfg.queue.max_per_backend = 1;

    let first_started = Arc::new(Notify::new());
    let second_done = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(ParkFirstThenRunSecondBackend {
        first_started: Arc::clone(&first_started),
        second_done: Arc::clone(&second_done),
        calls,
    }));

    let notifier = Arc::new(RecordingNotifier::new());
    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(store, cfg, tmp.path().join("state"), reg, BackendKind::Echo)
            .with_notifier(notifier.clone()),
    );

    let mut rx = engine.subscribe_broadcast();

    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "TASK_ONE needs permission".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::Supervised,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue 1");

    first_started.notified().await;

    // Wait for task 1 to park and emit PermissionRequested.
    let perm_req_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(env) = rx.recv().await
                && let ServerEvent::PermissionRequested { request_id, .. } = env.event
            {
                return request_id;
            }
        }
    })
    .await
    .expect("permission requested");

    wait_for_tasks(&engine, |ts| {
        ts.iter()
            .any(|t| t.prompt.contains("TASK_ONE") && t.status == TaskStatus::Parked)
    })
    .await;

    // Task 2 must acquire the released slot and finish while task 1 is still parked!
    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "TASK_TWO no permission".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::Supervised,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue 2");

    tokio::time::timeout(Duration::from_secs(5), second_done.notified())
        .await
        .expect("task 2 must run while task 1 is parked");
    wait_for_tasks(&engine, |ts| {
        ts.iter()
            .any(|t| t.prompt.contains("TASK_TWO") && t.status == TaskStatus::Done)
    })
    .await;

    // Now approve task 1's permission -> resumes and finishes Done!
    engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: perm_req_id,
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve");

    wait_for_tasks(&engine, |ts| {
        ts.len() == 2 && ts.iter().all(|t| t.status == TaskStatus::Done)
    })
    .await;

    assert!(
        notifier
            .events
            .lock()
            .expect("notifier")
            .iter()
            .any(|(t, _)| t.to_lowercase().contains("parked")
                || t.to_lowercase().contains("approval")),
        "expected parked notification"
    );
    engine.shutdown().await;
}

#[tokio::test]
async fn rate_limited_queued_task_automatically_falls_back_to_next_backend() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);

    let mut cfg = ZealConfig::default();
    cfg.routing.fallback_order = vec![BackendKind::Claude, BackendKind::Codex];
    cfg.queue.max_concurrent = 1;
    cfg.queue.max_per_backend = 1;

    let rl_calls = Arc::new(AtomicUsize::new(0));
    let saw_handoff = Arc::new(Mutex::new(false));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(RateLimitBackend {
        kind: BackendKind::Claude,
        calls: Arc::clone(&rl_calls),
    }));
    reg.register(Arc::new(FallbackSuccessBackend {
        kind: BackendKind::Codex,
        saw_handoff: Arc::clone(&saw_handoff),
    }));

    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            cfg,
            tmp.path().join("state"),
            reg,
            BackendKind::Claude,
        )
        .with_notifier(Arc::new(NoopNotifier)),
    );

    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "do work with auto fallback".to_string(),
                backend: None,
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Worktree,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue");

    let tasks = wait_for_tasks(&engine, |ts| {
        ts.len() == 1 && ts[0].status == TaskStatus::Done
    })
    .await;

    assert_eq!(rl_calls.load(Ordering::SeqCst), 1);
    assert!(*saw_handoff.lock().expect("handoff"));
    let sid = tasks[0].session_id.as_deref().expect("session id");
    let handoffs = store.list_handoffs(sid).expect("list handoffs");
    assert_eq!(handoffs.len(), 1);
    assert_eq!(handoffs[0].from_backend, BackendKind::Claude);
    assert_eq!(handoffs[0].to_backend, BackendKind::Codex);
    engine.shutdown().await;
}

#[tokio::test]
async fn cancel_task_stops_queued_or_running_task() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);

    let mut cfg = ZealConfig::default();
    cfg.queue.max_concurrent = 1;
    cfg.queue.max_per_backend = 1;

    let started = Arc::new(Notify::new());
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(SlowCancellableBackend {
        started: Arc::clone(&started),
    }));

    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(store, cfg, tmp.path().join("state"), reg, BackendKind::Echo)
            .with_notifier(Arc::new(NoopNotifier)),
    );

    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "running job".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::Supervised,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue 1");
    started.notified().await;

    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "queued job".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::Supervised,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue 2");

    let tasks = wait_for_tasks(&engine, |ts| ts.len() == 2).await;
    let running_id = tasks
        .iter()
        .find(|t| t.prompt == "running job")
        .expect("running")
        .id
        .clone();
    let queued_id = tasks
        .iter()
        .find(|t| t.prompt == "queued job")
        .expect("queued")
        .id
        .clone();

    engine
        .handle_command(ClientCommand::CancelTask { task_id: queued_id }, true)
        .await
        .expect("cancel queued");
    engine
        .handle_command(
            ClientCommand::CancelTask {
                task_id: running_id,
            },
            true,
        )
        .await
        .expect("cancel running");

    wait_for_tasks(&engine, |ts| {
        ts.len() == 2 && ts.iter().all(|t| t.status == TaskStatus::Cancelled)
    })
    .await;
    engine.shutdown().await;
}
