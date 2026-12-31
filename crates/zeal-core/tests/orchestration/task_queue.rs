#[path = "../../../zeal-workspace/tests/support/git.rs"]
mod git;

use serde_json::json;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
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

/// Only ends a hung test. A busy machine needs much longer than usual for the Git
/// processes that the awaited work starts.
const HANG_GUARD: Duration = Duration::from_secs(90);

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        git::run_git(dir, args);
    };
    run(&["init", "-b", "main"]);
    // A watcher per repository, which some systems start by default, can block Git.
    run(&["config", "core.fsmonitor", "false"]);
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
                let reply = on_permission(BackendPermissionQuery {
                    request_id: "perm-2".into(),
                    tool_name: "read_file".into(),
                    input: json!({"path":"a.txt"}),
                })
                .await;
                assert!(matches!(reply, BackendPermissionReply::Deny { .. }));
                let _ = event_tx
                    .send(BackendEvent::TokenDelta("task one resumed".to_string()))
                    .await;
            } else {
                for event in [
                    BackendEvent::ExternalSessionId("cli-two".to_string()),
                    BackendEvent::ModelReported("claude-sonnet-4-6".to_string()),
                    BackendEvent::ToolCallStarted {
                        call_id: "call-1".to_string(),
                        tool_name: "Bash".to_string(),
                        input_summary: "cargo check".to_string(),
                        target: Some("cargo check".to_string()),
                        detail: None,
                    },
                    BackendEvent::ToolCallCompleted {
                        call_id: "call-1".to_string(),
                        is_error: false,
                        summary: "ok".to_string(),
                        status: zeal_protocol::ToolCallStatus::Completed,
                        output: None,
                        total_output_bytes: None,
                        truncated: false,
                    },
                    BackendEvent::UsageUpdated {
                        input_tokens: Some(200_000),
                        cached_tokens: None,
                        output_tokens: Some(50),
                        cost_micros: Some(7),
                        context_window_tokens: None,
                    },
                    BackendEvent::TokenDelta("task two done".to_string()),
                ] {
                    let _ = event_tx.send(event).await;
                }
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

#[tokio::test]
async fn restart_recovers_interrupted_tasks_and_retries_after_cooldown() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("queue.db");
    let store = EventStore::open(&db).unwrap();
    let root = tmp.path().to_string_lossy().into_owned();
    let workspace_id = store.ensure_workspace(&root).unwrap();
    for status in [TaskStatus::Queued, TaskStatus::Running, TaskStatus::Parked] {
        store
            .insert_task(&zeal_core::TaskRecord {
                id: status.as_str().into(),
                workspace_id: workspace_id.clone(),
                workspace_root: root.clone(),
                prompt: "resume".into(),
                backend: None,
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: None,
                status,
                session_id: None,
                worktree_id: None,
                error: None,
                created_at: 1,
                finished_at: None,
            })
            .unwrap();
    }
    drop(store);
    let engine = CoreEngine::with_backends(
        EventStore::open(&db).unwrap(),
        ZealConfig::default(),
        tmp.path().join("state"),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    engine
        .rate_limits()
        .record_rate_limit(BackendKind::Echo, Some(now + 2), now);
    engine.start_task_queue().await;
    let tasks = engine.list_tasks().await.unwrap();
    assert_eq!(tasks[0].status, TaskStatus::Queued);
    for task in &tasks[1..] {
        assert_eq!(task.status, TaskStatus::Failed);
        assert_eq!(task.error.as_deref(), Some("interrupted by daemon restart"));
    }
    wait_for_tasks(&engine, |tasks| tasks[0].status == TaskStatus::Done).await;
    engine.shutdown().await;
}

async fn wait_for_tasks(
    engine: &CoreEngine,
    pred: impl Fn(&[TaskSummary]) -> bool,
) -> Vec<TaskSummary> {
    let deadline = tokio::time::Instant::now() + HANG_GUARD;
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
    cfg.privacy.generic_notifications = true;
    cfg.queue.max_concurrent = 2;
    cfg.queue.max_per_backend = 2;
    let worktree_root = TempDir::new().expect("worktree root");
    cfg.worktrees.root = Some(worktree_root.path().to_path_buf());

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
    let chosen = std::fs::canonicalize(worktree_root.path()).expect("root");
    for root in seen_roots.lock().expect("roots").iter() {
        assert!(
            std::fs::canonicalize(root)
                .expect("cwd")
                .starts_with(&chosen)
        );
    }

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
    let events = notifier.events.lock().expect("notifier").clone();
    assert!(!events.is_empty(), "expected completion notifications");
    assert!(
        events
            .iter()
            .all(|(_, body)| body == "Open Zeal for details."),
        "{events:?}"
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

    std::fs::write(
        tmp.path().join("hooks.toml"),
        r#"[[pre_tool]]
name = "guard"
command = ["zeal-missing-test-hook"]
tools = ["read_file"]
"#,
    )
    .unwrap();
    let notifier = Arc::new(RecordingNotifier::new());
    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            store.clone(),
            cfg,
            tmp.path().join("state"),
            reg,
            BackendKind::Echo,
        )
        .with_global_hooks(tmp.path().to_owned())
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
    let (perm_req_id, sid) = tokio::time::timeout(HANG_GUARD, async {
        loop {
            if let Ok(env) = rx.recv().await
                && let ServerEvent::PermissionRequested { request_id, .. } = env.event
            {
                return (request_id, env.session_id);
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
                model: Some("large".to_string()),
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::Supervised,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue 2");

    tokio::time::timeout(HANG_GUARD, second_done.notified())
        .await
        .expect("task 2 must run while task 1 is parked");
    let tasks = wait_for_tasks(&engine, |ts| {
        ts.iter()
            .any(|t| t.prompt.contains("TASK_TWO") && t.status == TaskStatus::Done)
    })
    .await;

    // The chat of the task shows its tool calls, can be continued, and is in the ledger.
    let second = tasks
        .iter()
        .find(|t| t.prompt.contains("TASK_TWO"))
        .and_then(|t| t.session_id.clone())
        .expect("session of task 2");
    let second_events = store.events_since(&second, 0).expect("events");
    let user_msg_seq = second_events
        .iter()
        .find(|env| matches!(env.event, ServerEvent::UserMessage { .. }))
        .expect("user message")
        .seq;
    let model_report = second_events
        .iter()
        .find_map(|env| match &env.event {
            ServerEvent::ModelReported { report } => Some(report.clone()),
            _ => None,
        })
        .expect("expected ModelReported from queued task");
    assert_eq!(model_report.turn_seq, user_msg_seq);
    assert_eq!(model_report.requested.as_deref(), Some("large"));
    assert_eq!(model_report.model, "claude-sonnet-4-6");
    let calls = second_events
        .into_iter()
        .filter(|env| {
            matches!(
                &env.event,
                ServerEvent::ToolCallStarted { call_id, .. }
                | ServerEvent::ToolCallCompleted { call_id, .. } if call_id == "call-1"
            )
        })
        .count();
    assert_eq!(calls, 2);
    let session = store.get_session(&second).expect("session");
    assert_eq!(session.external_session_id.as_deref(), Some("cli-two"));
    assert_eq!(session.model.as_deref(), Some("large"));
    let usage = store.usage_totals(Some(&second), 0).expect("usage");
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!(usage[0].model.as_deref(), Some("large"));
    assert_eq!((usage[0].turns, usage[0].incomplete_turns), (1, 0));
    assert_eq!(usage[0].input_tokens, Some(200_000));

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

    let rows = store.list_permission_audit(&sid).unwrap();
    assert!(rows.iter().any(|r| r.tool_name == "write_file"
        && r.decision == zeal_protocol::PermissionDecision::AllowOnce
        && r.decided_by != "broker:auto"));
    assert!(
        rows.iter()
            .any(|r| r.decision == zeal_protocol::PermissionDecision::Deny
                && r.rule_matched == "hook:guard")
    );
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

    // An agent in a chat that waits for an answer notifies too.
    let chat = store
        .create_session_with_options(
            &repo.to_string_lossy(),
            None,
            BackendKind::Echo,
            None,
            AutonomyMode::Supervised,
        )
        .expect("chat")
        .id;
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: chat.clone(),
                content: "TASK_ONE in a chat".to_string(),
            },
            true,
        )
        .await
        .expect("send");
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let env = rx.recv().await.expect("event");
            match env.event {
                ServerEvent::PermissionRequested { request_id, .. } if env.session_id == chat => {
                    engine
                        .handle_command(
                            ClientCommand::DenyPermission {
                                request_id,
                                reason: None,
                            },
                            true,
                        )
                        .await
                        .expect("deny");
                }
                ServerEvent::PermissionResolved { .. } if env.session_id == chat => break,
                _ => {}
            }
        }
    })
    .await
    .expect("the chat asks");
    let titles: Vec<String> = notifier
        .events
        .lock()
        .expect("notifier")
        .iter()
        .map(|(title, _)| title.clone())
        .collect();
    assert_eq!(
        titles
            .iter()
            .filter(|title| *title == "Zeal Approval Required")
            .count(),
        1,
        "{titles:?}"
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

#[tokio::test]
async fn verification_gate_requires_trust_rejects_shell_ops_and_enforces_exit_code() {
    use zeal_protocol::WorkspaceRef;

    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".zeal")).expect("create repo");
    init_git_repo(&repo);
    // Add a repo-local config so WorkspaceTrust produces a pinnable bundle hash.
    std::fs::write(repo.join(".zeal/config.toml"), "[permissions]\n").expect("write config");

    struct OkBackend;
    impl AgentBackend for OkBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Echo
        }
        fn run_turn<'a>(
            &'a self,
            _req: BackendTurnRequest,
            event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            _cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            Box::pin(async move {
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let mut cfg = ZealConfig::default();
    cfg.queue.max_concurrent = 1;
    cfg.queue.max_per_backend = 1;
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(OkBackend));

    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(store, cfg, tmp.path().join("state"), reg, BackendKind::Echo)
            .with_notifier(Arc::new(NoopNotifier)),
    );

    // 1. Untrusted workspace -> verification_gate MUST fail closed (D19).
    let ok_cmd = if cfg!(windows) {
        "cmd /C exit 0"
    } else {
        "true"
    };
    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "gate untrusted".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: Some(ok_cmd.to_string()),
            },
            true,
        )
        .await
        .expect("enqueue untrusted");
    let tasks = wait_for_tasks(&engine, |ts| {
        ts.iter()
            .any(|t| t.prompt == "gate untrusted" && t.status == TaskStatus::Failed)
    })
    .await;
    let err = tasks
        .iter()
        .find(|t| t.prompt == "gate untrusted")
        .and_then(|t| t.error.as_deref())
        .unwrap_or("");
    assert!(
        err.to_lowercase().contains("trust"),
        "expected trust error, got '{err}'"
    );

    // Grant trust to repo.
    let zeal_core::CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
        bundle_sha256: Some(sha),
        ..
    }) = engine
        .handle_command(
            ClientCommand::GetWorkspaceTrust {
                workspace: WorkspaceRef::Path {
                    workspace_root: repo.to_string_lossy().into_owned(),
                },
            },
            true,
        )
        .await
        .expect("get trust")
    else {
        panic!("expected WorkspaceTrustStatus with bundle_sha256");
    };
    engine
        .handle_command(
            ClientCommand::TrustWorkspace {
                workspace: WorkspaceRef::Path {
                    workspace_root: repo.to_string_lossy().into_owned(),
                },
                bundle_sha256: sha,
            },
            true,
        )
        .await
        .expect("grant trust");

    // 2. Shell metacharacter rejected even when trusted.
    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "gate shell op".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: Some("echo hi && echo bye".to_string()),
            },
            true,
        )
        .await
        .expect("enqueue shell op");
    wait_for_tasks(&engine, |ts| {
        ts.iter()
            .any(|t| t.prompt == "gate shell op" && t.status == TaskStatus::Failed)
    })
    .await;

    // 3. Trusted exit-0 passes -> Done.
    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "gate pass".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: Some(ok_cmd.to_string()),
            },
            true,
        )
        .await
        .expect("enqueue pass");
    wait_for_tasks(&engine, |ts| {
        ts.iter()
            .any(|t| t.prompt == "gate pass" && t.status == TaskStatus::Done)
    })
    .await;

    // 4. Trusted non-zero exit fails -> Failed.
    let fail_cmd = if cfg!(windows) {
        "cmd /C exit 1"
    } else {
        "false"
    };
    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "gate fail".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: Some(fail_cmd.to_string()),
            },
            true,
        )
        .await
        .expect("enqueue fail");
    wait_for_tasks(&engine, |ts| {
        ts.iter()
            .any(|t| t.prompt == "gate fail" && t.status == TaskStatus::Failed)
    })
    .await;

    engine.shutdown().await;
}

#[tokio::test]
async fn rate_limit_fallback_broadcasts_handoff_and_cancel_turn_cancels_parked_task() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);

    // 1. Broadcast HandoffCreated + SessionUpdated on rate-limit fallback.
    let mut cfg = ZealConfig::default();
    cfg.routing.fallback_order = vec![BackendKind::Claude, BackendKind::Codex];
    cfg.queue.max_concurrent = 1;
    cfg.queue.max_per_backend = 1;

    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(RateLimitBackend {
        kind: BackendKind::Claude,
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    reg.register(Arc::new(FallbackSuccessBackend {
        kind: BackendKind::Codex,
        saw_handoff: Arc::new(Mutex::new(false)),
    }));

    let store = Arc::new(EventStore::open(&tmp.path().join("rl.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            store,
            cfg,
            tmp.path().join("state"),
            reg,
            BackendKind::Claude,
        )
        .with_notifier(Arc::new(NoopNotifier)),
    );
    let mut rx = engine.subscribe_broadcast();

    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "broadcast handoff".to_string(),
                backend: None,
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue");
    wait_for_tasks(&engine, |ts| {
        ts.len() == 1 && ts[0].status == TaskStatus::Done
    })
    .await;

    let mut saw_handoff_ev = false;
    let mut saw_session_upd = false;
    while let Ok(env) = rx.try_recv() {
        match env.event {
            ServerEvent::HandoffCreated { .. } => saw_handoff_ev = true,
            ServerEvent::SessionUpdated { .. } => saw_session_upd = true,
            _ => {}
        }
    }
    assert!(saw_handoff_ev, "expected HandoffCreated broadcast");
    assert!(saw_session_upd, "expected SessionUpdated broadcast");
    engine.shutdown().await;

    // 2. CancelTurn on a parked task's session cancels the task.
    let mut cfg2 = ZealConfig::default();
    cfg2.queue.max_concurrent = 1;
    cfg2.queue.max_per_backend = 1;
    let mut reg2 = BackendRegistry::new();
    reg2.register(Arc::new(ParkFirstThenRunSecondBackend {
        first_started: Arc::new(Notify::new()),
        second_done: Arc::new(Notify::new()),
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    let store2 = Arc::new(EventStore::open(&tmp.path().join("park.db")).expect("db2"));
    let engine2 = Arc::new(
        CoreEngine::with_shared_store(
            store2,
            cfg2,
            tmp.path().join("state2"),
            reg2,
            BackendKind::Echo,
        )
        .with_notifier(Arc::new(NoopNotifier)),
    );
    engine2
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "TASK_ONE".to_string(),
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
        .expect("enqueue parked");
    let parked = wait_for_tasks(&engine2, |ts| {
        ts.len() == 1 && ts[0].status == TaskStatus::Parked
    })
    .await;
    let sid = parked[0].session_id.clone().expect("session id");
    engine2
        .handle_command(ClientCommand::CancelTurn { session_id: sid }, true)
        .await
        .expect("cancel turn");
    wait_for_tasks(&engine2, |ts| {
        ts.len() == 1 && ts[0].status == TaskStatus::Cancelled
    })
    .await;
    engine2.shutdown().await;
}

#[tokio::test]
async fn informational_rate_limit_on_succeeded_turn_does_not_trigger_fallback() {
    struct WarnThenOkBackend {
        kind: BackendKind,
        calls: Arc<AtomicUsize>,
    }
    impl AgentBackend for WarnThenOkBackend {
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
                        message: "soft warning".to_string(),
                    })
                    .await;
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);

    let mut cfg = ZealConfig::default();
    cfg.routing.fallback_order = vec![BackendKind::Claude, BackendKind::Codex];
    let claude_calls = Arc::new(AtomicUsize::new(0));
    let codex_calls = Arc::new(AtomicUsize::new(0));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(WarnThenOkBackend {
        kind: BackendKind::Claude,
        calls: Arc::clone(&claude_calls),
    }));
    reg.register(Arc::new(WarnThenOkBackend {
        kind: BackendKind::Codex,
        calls: Arc::clone(&codex_calls),
    }));

    let store = Arc::new(EventStore::open(&tmp.path().join("info.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            store,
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
                prompt: "soft warn ok".to_string(),
                backend: None,
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue");
    wait_for_tasks(&engine, |ts| {
        ts.len() == 1 && ts[0].status == TaskStatus::Done
    })
    .await;
    assert_eq!(claude_calls.load(Ordering::SeqCst), 1);
    assert_eq!(codex_calls.load(Ordering::SeqCst), 0);
    engine.shutdown().await;
}

#[tokio::test]
async fn rate_limit_fallback_skips_a_turned_off_provider_and_the_paid_api() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");

    let mut cfg = ZealConfig::default();
    cfg.routing.fallback_order = vec![BackendKind::Claude, BackendKind::Codex, BackendKind::Native];
    cfg.providers.disabled = vec![zeal_core::ProviderId::Codex];

    let calls = Arc::new(AtomicUsize::new(0));
    let ran_elsewhere = Arc::new(Mutex::new(false));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(RateLimitBackend {
        kind: BackendKind::Claude,
        calls: Arc::clone(&calls),
    }));
    for kind in [BackendKind::Codex, BackendKind::Native] {
        reg.register(Arc::new(FallbackSuccessBackend {
            kind,
            saw_handoff: Arc::clone(&ran_elsewhere),
        }));
    }
    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            store,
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
                prompt: "do work".to_string(),
                backend: None,
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue");

    wait_for_tasks(&engine, |ts| {
        ts.len() == 1 && ts[0].status == TaskStatus::Failed
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!*ran_elsewhere.lock().expect("flag"));
    engine.shutdown().await;
}

#[tokio::test]
async fn notifications_respect_background_only_focus_and_avoid_duplicates() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir repo");

    let mut cfg = ZealConfig::default();
    cfg.queue.notifications_enabled = true;
    cfg.notifications.task_completed = true;
    cfg.notifications.only_when_unfocused = true;

    let notifier = Arc::new(RecordingNotifier::new());
    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            store,
            cfg,
            tmp.path().join("state"),
            BackendRegistry::default_with_claude_and_echo(zeal_agents::ClaudeCodeConfig::default()),
            BackendKind::Echo,
        )
        .with_notifier(Arc::clone(&notifier) as Arc<dyn Notifier>),
    );

    // Unprivileged callers cannot spoof window focus (D18).
    let unpriv = engine
        .handle_command(ClientCommand::SetWindowFocus { focused: true }, false)
        .await
        .expect("unpriv focus");
    assert!(matches!(unpriv, zeal_core::CommandOutcome::Rejected { .. }));

    // Register an authenticated caller and mark it focused.
    let caller = engine.register_caller();
    let focused = engine
        .handle_command_from_caller(
            ClientCommand::SetWindowFocus { focused: true },
            true,
            caller.id(),
        )
        .await
        .expect("set focus true");
    assert!(matches!(
        focused,
        zeal_core::CommandOutcome::Accepted { .. }
    ));

    // A task reads as done shortly before its notification, so the background task runs
    // first and its notification is awaited. A focused caller that left suppresses nothing.
    drop(caller);
    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "background task".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue background");
    tokio::time::timeout(HANG_GUARD, async {
        while notifier.events.lock().expect("notifier lock").is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("background notification");

    // While a caller is focused, a completion must be suppressed.
    let caller = engine.register_caller();
    engine
        .handle_command_from_caller(
            ClientCommand::SetWindowFocus { focused: true },
            true,
            caller.id(),
        )
        .await
        .expect("set focus true");
    let mut rx = engine.subscribe_broadcast();
    engine
        .handle_command(
            ClientCommand::EnqueueTask {
                workspace_root: repo.to_string_lossy().into_owned(),
                prompt: "focused task".to_string(),
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Local,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: None,
            },
            true,
        )
        .await
        .expect("enqueue focused");
    // On this single-threaded runtime the notification follows the last queue update at once.
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            if let ServerEvent::TaskQueueUpdated { tasks } = rx.recv().await.expect("event").event
                && tasks.len() == 2
                && tasks.iter().all(|task| task.status == TaskStatus::Done)
            {
                break;
            }
        }
    })
    .await
    .expect("focused task ends");
    let delivered = notifier.events.lock().expect("notifier lock").clone();
    assert_eq!(
        delivered.len(),
        1,
        "expected exactly one notification without duplicates: {delivered:?}"
    );
    assert!(delivered[0].0.contains("Completed"));
    assert!(delivered[0].1.contains("background task"), "{delivered:?}");
    engine.shutdown().await;
}
