//! Persistent unattended background task queue with concurrency limits,
//! parked-on-permission slot release, native OS notifications, and automatic
//! rate-limit fallback routing (D13, D14, D20).

use crate::CoreError;
use crate::activity;
use crate::bridge::{AgentCapability, CapabilityRegistry, DEFAULT_MAX_DELEGATION_DEPTH};
use crate::config::{LiveConfig, NotificationConfig, PrivacyConfig};
use crate::engine::background::{Ledger, Permissions, Role, add_usage, client_event};
use crate::engine::{
    BackendRegistry, PendingPermission, SessionActivityState, persist_and_broadcast,
    resolve_acp_agent_config, short_ident,
};
use crate::handoff::{HandoffRecord, build_handoff_bundle};
use crate::hooks::{Hook, HookContext, HookSource, run_hook_in};
use crate::orchestrator::Orchestrator;
use crate::permissions::{PermissionBroker, redact_secrets};
use crate::questions::LiveQuestions;
use crate::routing::RateLimitTracker;
use crate::sandbox::{
    SandboxNetwork, apply_account, build_queue_sandbox_policy, gate_sandbox_policy,
};
use crate::storage::WorktreeUses;
use crate::store::{EventStore, TaskRecord, WorktreeRecord, now_unix_secs};
use crate::trust::WorkspaceTrust;
use crate::turn_text::RedactedEvents;
use crate::usage::TurnUsage;
use crate::worktree_location::WorktreeLocations;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;
use zeal_agents::{
    AcpBackend, AgentBackend, BackendEvent, BackendTurnRequest, BridgeEndpointConfig,
};
use zeal_protocol::{
    ActivityKind, AutonomyMode, BackendKind, EventEnvelope, HookStage, ServerEvent, TaskIsolation,
    TaskStatus, TaskSummary, WorkspaceTrustState, WorktreeStatus,
};
use zeal_workspace::{find_git, resolve_worktree_execution_dir};

/// Abstract desktop notification sink (suppressible in tests and headless CI).
pub trait Notifier: Send + Sync {
    fn notify(&self, title: &str, body: &str);
}

/// Native OS notification sink powered by `notify-rust`.
#[derive(Debug, Default)]
pub struct OsNotifier;

impl Notifier for OsNotifier {
    fn notify(&self, title: &str, body: &str) {
        let title = title.to_string();
        let body = body.to_string();
        std::thread::spawn(move || {
            if let Err(err) = notify_rust::Notification::new()
                .summary(&title)
                .body(&body)
                .show()
            {
                debug!(error = %err, "desktop notification failed");
            }
        });
    }
}

/// No-op notification sink used when notifications are disabled or in tests.
#[derive(Debug, Default)]
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn notify(&self, _title: &str, _body: &str) {}
}

/// The body a notification may show. Titles are fixed text.
fn notification_body(privacy: &PrivacyConfig, body: &str) -> String {
    if privacy.mode || privacy.generic_notifications {
        "Open Zeal for details.".to_string()
    } else {
        redact_secrets(body)
    }
}

/// Parameters for enqueuing a new background task.
#[derive(Debug, Clone)]
pub struct EnqueueTaskRequest {
    pub workspace_root: String,
    pub prompt: String,
    pub backend: Option<BackendKind>,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub isolation: TaskIsolation,
    pub autonomy_mode: AutonomyMode,
    pub verification_gate: Option<String>,
}

struct RunningTaskState {
    backend: BackendKind,
    pending_asks: usize,
    cancel: CancellationToken,
    session_id: Option<String>,
}

#[derive(Default)]
struct SchedulerState {
    started: bool,
    running: HashMap<String, RunningTaskState>,
    session_to_task: HashMap<String, String>,
}

impl SchedulerState {
    fn active_slots(&self) -> usize {
        self.running
            .values()
            .filter(|t| t.pending_asks == 0)
            .count()
    }

    fn backend_slots(&self, backend: BackendKind) -> usize {
        self.running
            .values()
            .filter(|t| t.pending_asks == 0 && t.backend == backend)
            .count()
    }
}

/// Context shared with spawned background task workers.
#[derive(Clone)]
pub(crate) struct QueueDeps {
    pub(crate) store: Arc<EventStore>,
    pub(crate) write_lock: Arc<Mutex<()>>,
    pub(crate) tx: broadcast::Sender<EventEnvelope>,
    pub(crate) backends: Arc<BackendRegistry>,
    pub(crate) broker: Arc<PermissionBroker>,
    pub(crate) live_questions: LiveQuestions,
    pub(crate) pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
    pub(crate) session_activity: Arc<SessionActivityState>,
    pub(crate) rate_limits: Arc<RateLimitTracker>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) orchestrator: Arc<Orchestrator>,
    pub(crate) child_pid_hook: Arc<std::sync::Mutex<Option<zeal_agents::ChildPidCallback>>>,
    pub(crate) child_pid_exit_hook: Arc<std::sync::Mutex<Option<zeal_agents::ChildPidCallback>>>,
    pub(crate) bridge_url: Arc<tokio::sync::OnceCell<String>>,
    pub(crate) sandbox_network: Arc<SandboxNetwork>,
    pub(crate) state_dir: PathBuf,
    pub(crate) config: LiveConfig,
    pub(crate) worktree_uses: Arc<WorktreeUses>,
    pub(crate) worktree_locations: Arc<WorktreeLocations>,
    pub(crate) default_backend: BackendKind,
}

/// SQLite-backed background task queue scheduler.
pub struct TaskQueueScheduler {
    pub(crate) deps: QueueDeps,
    notifier: std::sync::RwLock<Arc<dyn Notifier>>,
    focused_callers: std::sync::RwLock<HashSet<u64>>,
    state: Arc<Mutex<SchedulerState>>,
    wake: Arc<Notify>,
    shutdown: CancellationToken,
}

impl TaskQueueScheduler {
    /// Creates a new [`TaskQueueScheduler`] with `notifier`.
    #[must_use]
    pub(crate) fn new(deps: QueueDeps, notifier: Arc<dyn Notifier>) -> Self {
        Self {
            deps,
            notifier: std::sync::RwLock::new(notifier),
            focused_callers: std::sync::RwLock::new(HashSet::new()),
            state: Arc::new(Mutex::new(SchedulerState::default())),
            wake: Arc::new(Notify::new()),
            shutdown: CancellationToken::new(),
        }
    }

    /// Replaces the active notification sink (e.g. `OsNotifier` in production CLI).
    pub fn set_notifier(&self, notifier: Arc<dyn Notifier>) {
        if let Ok(mut slot) = self.notifier.write() {
            *slot = notifier;
        }
    }

    /// Dispatches again, because changed settings may let more tasks run.
    pub(crate) fn settings_changed(&self) {
        self.wake.notify_one();
    }

    /// Records whether an authenticated UI caller currently has window focus.
    pub(crate) fn set_caller_focus(&self, caller_id: u64, focused: bool) {
        if let Ok(mut set) = self.focused_callers.write() {
            if focused {
                set.insert(caller_id);
            } else {
                set.remove(&caller_id);
            }
        }
    }

    /// Removes a disconnected caller from the focused set so a closed window never
    /// suppresses future notifications.
    pub(crate) fn clear_caller_focus(&self, caller_id: u64) {
        if let Ok(mut set) = self.focused_callers.write() {
            set.remove(&caller_id);
        }
    }

    /// Returns `true` if any authenticated UI caller currently reports window focus.
    #[must_use]
    pub(crate) fn has_focused_caller(&self) -> bool {
        self.focused_callers
            .read()
            .map(|set| !set.is_empty())
            .unwrap_or(false)
    }

    /// Returns `true` if `session_id` is currently owned by a queued background task
    /// (whose lifecycle emits its own single completion/failure notification).
    pub(crate) async fn is_task_session(&self, session_id: &str) -> bool {
        let st = self.state.lock().await;
        st.session_to_task.contains_key(session_id)
    }

    fn notify(&self, wanted: fn(&NotificationConfig) -> bool, title: &str, body: &str) {
        let config = self.deps.config.current();
        if !config.queue.notifications_enabled || !wanted(&config.notifications) {
            return;
        }
        if config.notifications.only_when_unfocused && self.has_focused_caller() {
            return;
        }
        if let Ok(sink) = self.notifier.read() {
            sink.notify(title, &notification_body(&config.privacy, body));
        }
    }

    /// Tells the user that an agent in a chat waits for an answer.
    pub(crate) fn notify_approval(&self, summary: &str) {
        self.notify(|on| on.approval_required, "Zeal Approval Required", summary);
    }

    /// Tells the user that an interactive chat turn finished.
    pub(crate) fn notify_turn_completed(&self, summary: &str) {
        self.notify(|on| on.task_completed, "Zeal Turn Completed", summary);
    }

    /// Tells the user that an interactive chat turn failed.
    pub(crate) fn notify_turn_failed(&self, error: &str) {
        self.notify(|on| on.task_failed, "Zeal Turn Failed", error);
    }

    /// Ensures the background dispatch loop is running.
    pub async fn start(self: &Arc<Self>) {
        let mut st = self.state.lock().await;
        if st.started {
            return;
        }
        st.started = true;
        drop(st);

        // Recover any tasks left Running/Parked by a prior crashed daemon.
        let store_rec = Arc::clone(&self.deps.store);
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(tasks) = store_rec.list_tasks() {
                for task in tasks {
                    if matches!(task.status, TaskStatus::Running | TaskStatus::Parked) {
                        let _ = store_rec.update_task_status(
                            &task.id,
                            TaskStatus::Failed,
                            Some("interrupted by daemon restart"),
                            Some(now_unix_secs()),
                        );
                    }
                }
            }
        })
        .await;

        let scheduler = Arc::clone(self);
        tokio::spawn(async move {
            scheduler.run_loop().await;
        });
    }

    /// Tasks that are running or wait for an approval.
    pub(crate) async fn running_count(&self) -> usize {
        self.state.lock().await.running.len()
    }

    /// Keeps tasks from starting while the result lives. `None` if one runs already.
    pub(crate) async fn hold_if_idle(&self) -> Option<impl Sized> {
        let state = self.state.lock().await;
        state.running.is_empty().then_some(state)
    }

    /// Stops the scheduler loop and cancels all active background tasks.
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        let cancels: Vec<CancellationToken> = {
            let st = self.state.lock().await;
            st.running.values().map(|r| r.cancel.clone()).collect()
        };
        for c in cancels {
            c.cancel();
        }
        self.wake.notify_waiters();
    }

    /// Persists a new queued task, emits `TaskQueueUpdated`, and wakes the dispatcher.
    pub async fn enqueue(
        self: &Arc<Self>,
        req: EnqueueTaskRequest,
    ) -> Result<TaskSummary, CoreError> {
        self.start().await;
        let store = Arc::clone(&self.deps.store);
        let task_id = format!("task-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let rec = tokio::task::spawn_blocking(move || {
            let workspace_id = store.ensure_workspace(&req.workspace_root)?;
            let record = TaskRecord {
                id: task_id,
                workspace_id,
                workspace_root: req.workspace_root,
                prompt: req.prompt,
                backend: req.backend,
                model: req.model,
                acp_agent: req.acp_agent,
                isolation: req.isolation,
                autonomy_mode: req.autonomy_mode,
                verification_gate: req.verification_gate,
                status: TaskStatus::Queued,
                session_id: None,
                worktree_id: None,
                error: None,
                created_at: now_unix_secs(),
                finished_at: None,
            };
            store.insert_task(&record)?;
            Ok::<_, CoreError>(record)
        })
        .await
        .map_err(|err| CoreError::Internal(format!("enqueue task failed: {err}")))??;

        let summary = rec.to_summary();
        self.emit_queue_updated().await;
        self.wake.notify_one();
        Ok(summary)
    }

    /// Lists all persisted tasks ordered by creation time.
    pub async fn list(&self) -> Result<Vec<TaskSummary>, CoreError> {
        let store = Arc::clone(&self.deps.store);
        let records = tokio::task::spawn_blocking(move || store.list_tasks())
            .await
            .map_err(|err| CoreError::Internal(format!("list tasks failed: {err}")))??;
        Ok(records.iter().map(TaskRecord::to_summary).collect())
    }

    /// Cancels a queued, running, or parked task (and any child subagents it spawned).
    pub async fn cancel(&self, task_id: &str) -> Result<bool, CoreError> {
        let (cancel_tok, session_id) = {
            let st = self.state.lock().await;
            match st.running.get(task_id) {
                Some(r) => (Some(r.cancel.clone()), r.session_id.clone()),
                None => (None, None),
            }
        };
        if let Some(tok) = cancel_tok {
            tok.cancel();
        }
        if let Some(sid) = session_id {
            self.deps.orchestrator.cancel_children(&sid);
        }
        let store = Arc::clone(&self.deps.store);
        let tid = task_id.to_string();
        let updated = tokio::task::spawn_blocking(move || {
            let rec = store.get_task(&tid)?;
            if matches!(
                rec.status,
                TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled
            ) {
                return Ok::<_, CoreError>(false);
            }
            store.update_task_status(&tid, TaskStatus::Cancelled, None, Some(now_unix_secs()))?;
            Ok(true)
        })
        .await
        .map_err(|err| CoreError::Internal(format!("cancel task failed: {err}")))??;
        if updated {
            self.emit_queue_updated().await;
            self.wake.notify_one();
        }
        Ok(updated)
    }

    /// Whether a task that has not ended yet works in `session_id`.
    pub(crate) async fn runs_session(&self, session_id: &str) -> bool {
        let st = self.state.lock().await;
        st.session_to_task.contains_key(session_id)
    }

    /// Cancels the queued/running/parked task owning `session_id`, if any.
    pub async fn cancel_by_session(&self, session_id: &str) {
        let task_id = {
            let st = self.state.lock().await;
            st.session_to_task.get(session_id).cloned()
        };
        if let Some(tid) = task_id {
            let _ = self.cancel(&tid).await;
        }
    }

    /// Marks the task owning `session_id` as `Parked`, releases its concurrency
    /// slot so waiting tasks can run, emits `TaskQueueUpdated`, and notifies the user.
    pub async fn on_permission_requested(&self, session_id: &str, summary: &str) {
        let task_id = {
            let mut st = self.state.lock().await;
            let Some(tid) = st.session_to_task.get(session_id).cloned() else {
                return;
            };
            if let Some(running) = st.running.get_mut(&tid) {
                running.pending_asks = running.pending_asks.saturating_add(1);
            }
            tid
        };
        let store = Arc::clone(&self.deps.store);
        let tid = task_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store.update_task_status(&tid, TaskStatus::Parked, None, None)
        })
        .await;
        self.emit_queue_updated().await;
        self.notify(
            |on| on.approval_required,
            "Zeal Task Parked (Approval Required)",
            &format!("{task_id}: {summary}"),
        );
        self.wake.notify_one();
    }

    /// Transitions a parked task back to `Running` once its permission request resolves.
    pub async fn on_permission_resolved(&self, session_id: &str) {
        let (task_id, still_parked) = {
            let mut st = self.state.lock().await;
            let Some(tid) = st.session_to_task.get(session_id).cloned() else {
                return;
            };
            let parked = if let Some(running) = st.running.get_mut(&tid) {
                running.pending_asks = running.pending_asks.saturating_sub(1);
                running.pending_asks > 0
            } else {
                false
            };
            (tid, parked)
        };
        if still_parked {
            return;
        }
        let store = Arc::clone(&self.deps.store);
        let _ = tokio::task::spawn_blocking(move || {
            store.update_task_status(&task_id, TaskStatus::Running, None, None)
        })
        .await;
        self.emit_queue_updated().await;
    }

    async fn emit_queue_updated(&self) {
        if let Ok(tasks) = self.list().await {
            let _ = self.deps.tx.send(EventEnvelope {
                session_id: String::new(),
                seq: 0,
                event: ServerEvent::TaskQueueUpdated { tasks },
            });
        }
    }

    async fn run_loop(self: Arc<Self>) {
        loop {
            if self.shutdown.is_cancelled() {
                break;
            }
            let reset = self.dispatch_ready().await;
            let retry = async {
                if let Some(at) = reset {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default();
                    tokio::time::sleep(Duration::from_secs(at as u64).saturating_sub(now)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                () = self.shutdown.cancelled() => break,
                () = self.wake.notified() => {}
                () = retry => {}
            }
        }
    }

    async fn dispatch_ready(self: &Arc<Self>) -> Option<i64> {
        let config = self.deps.config.current();
        let limits = config.queue.clone();
        let max_concurrent = limits.max_concurrent.max(1);
        let max_per_backend = limits.max_per_backend.max(1);
        let available = self.deps.backends.kinds();

        let store = Arc::clone(&self.deps.store);
        let Ok(Ok(tasks)) = tokio::task::spawn_blocking(move || store.list_tasks()).await else {
            return None;
        };

        let mut retry_at: Option<i64> = None;
        let mut launched = false;
        for task in tasks {
            if task.status != TaskStatus::Queued {
                continue;
            }
            let enabled =
                |kind| config.route_enabled(kind, task.model.as_deref(), task.acp_agent.as_deref());
            let chosen_backend = match task.backend {
                // A task that needs a turned-off provider waits until it is on again.
                Some(b) if !enabled(b) => continue,
                Some(b) => Ok(b),
                None => self.deps.rate_limits.resolve_enabled(
                    Some(self.deps.default_backend),
                    &available,
                    enabled,
                    now_unix_secs(),
                ),
            };
            let backend_kind = match chosen_backend {
                Ok(kind) => kind,
                Err(Some(at)) => {
                    retry_at = Some(retry_at.map_or(at, |old| old.min(at)));
                    continue;
                }
                Err(None) => continue,
            };

            let can_start = {
                let mut st = self.state.lock().await;
                if st.running.contains_key(&task.id) {
                    false
                } else if st.active_slots() >= max_concurrent {
                    break;
                } else if st.backend_slots(backend_kind) >= max_per_backend {
                    false
                } else {
                    let cancel = self.shutdown.child_token();
                    st.running.insert(
                        task.id.clone(),
                        RunningTaskState {
                            backend: backend_kind,
                            pending_asks: 0,
                            cancel,
                            session_id: task.session_id.clone(),
                        },
                    );
                    true
                }
            };
            if !can_start {
                continue;
            }

            // Re-check DB status so a concurrent CancelTask is never overwritten to Running.
            let store_upd = Arc::clone(&self.deps.store);
            let tid = task.id.clone();
            let claimed = tokio::task::spawn_blocking(move || {
                let cur = store_upd.get_task(&tid)?;
                if cur.status != TaskStatus::Queued {
                    return Ok::<_, CoreError>(false);
                }
                store_upd.update_task_status(&tid, TaskStatus::Running, None, None)?;
                Ok(true)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
            if !claimed {
                self.state.lock().await.running.remove(&task.id);
                continue;
            }
            launched = true;

            let scheduler = Arc::clone(self);
            tokio::spawn(async move {
                scheduler.execute_task(task, backend_kind).await;
            });
        }

        if launched {
            self.emit_queue_updated().await;
        }
        retry_at
    }

    async fn execute_task(self: Arc<Self>, task: TaskRecord, initial_backend: BackendKind) {
        let cancel = {
            let st = self.state.lock().await;
            match st.running.get(&task.id) {
                Some(r) => r.cancel.clone(),
                None => return,
            }
        };

        let result = self
            .run_task_lifecycle(&task, initial_backend, &cancel)
            .await;

        let (final_status, error_msg) = match result {
            Ok(()) => (TaskStatus::Done, None),
            Err(TaskOutcomeError::Cancelled) => (TaskStatus::Cancelled, None),
            Err(TaskOutcomeError::Failed(msg)) => (TaskStatus::Failed, Some(redact_secrets(&msg))),
        };

        let store = Arc::clone(&self.deps.store);
        let tid = task.id.clone();
        let err_clone = error_msg.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(cur) = store.get_task(&tid)
                && cur.status == TaskStatus::Cancelled
            {
                return;
            }
            let _ = store.update_task_status(
                &tid,
                final_status,
                err_clone.as_deref(),
                Some(now_unix_secs()),
            );
        })
        .await;

        {
            let mut st = self.state.lock().await;
            if let Some(removed) = st.running.remove(&task.id)
                && let Some(sid) = removed.session_id
            {
                st.session_to_task.remove(&sid);
            }
        }

        self.emit_queue_updated().await;
        match final_status {
            TaskStatus::Done => {
                self.notify(
                    |on| on.task_completed,
                    "Zeal Task Completed",
                    &format!("{}: {}", task.id, task.prompt),
                );
            }
            TaskStatus::Failed => {
                self.notify(
                    |on| on.task_failed,
                    "Zeal Task Failed",
                    &format!("{}: {}", task.id, error_msg.unwrap_or_default()),
                );
            }
            _ => {}
        }
        self.wake.notify_one();
    }

    async fn run_task_lifecycle(
        self: &Arc<Self>,
        task: &TaskRecord,
        initial_backend: BackendKind,
        cancel: &CancellationToken,
    ) -> Result<(), TaskOutcomeError> {
        // A task keeps the settings it started with.
        let config = self.deps.config.current();
        let uses = Arc::clone(&self.deps.worktree_uses);
        let root = PathBuf::from(&task.workspace_root);
        // Held until the task ends.
        let _root_use = tokio::task::spawn_blocking(move || uses.acquire_root(&root))
            .await
            .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?
            .map_err(TaskOutcomeError::Failed)?;
        let store = Arc::clone(&self.deps.store);
        let ws_root = task.workspace_root.clone();
        let title = format!("Queue: {}", one_line_short(&task.prompt));
        let model = task.model.clone();
        let acp_agent = task.acp_agent.clone().or_else(|| {
            (initial_backend == BackendKind::Acp).then(|| config.acp.default_agent.clone())
        });
        let mode = task.autonomy_mode;
        let session = tokio::task::spawn_blocking(move || {
            store.create_session_full(
                &ws_root,
                Some(&title),
                initial_backend,
                model.as_deref(),
                acp_agent.as_deref(),
                None,
                mode,
            )
        })
        .await
        .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?
        .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?;

        let session_id = session.id.clone();
        {
            let mut st = self.state.lock().await;
            if let Some(r) = st.running.get_mut(&task.id) {
                r.session_id = Some(session_id.clone());
            }
            st.session_to_task
                .insert(session_id.clone(), task.id.clone());
        }

        // For Worktree isolation, keep session.workspace_root at primary repo so
        // ApplyWorktreeHunks merges back cleanly, while executing turns in worktree_path.
        let _worktree_use;
        let (work_dir, worktree_id) = match task.isolation {
            TaskIsolation::Local => {
                _worktree_use = None;
                (PathBuf::from(&task.workspace_root), None)
            }
            TaskIsolation::Worktree => {
                let root = PathBuf::from(&task.workspace_root);
                let git_bin = config.checkpoints.git_binary.clone();
                let s_short = short_ident(&session_id, "q");
                let wt_id = format!("q-{}", &Uuid::new_v4().simple().to_string()[..8]);
                // Held until the task ends.
                _worktree_use = self.deps.worktree_uses.acquire(&wt_id);
                let locations = Arc::clone(&self.deps.worktree_locations);
                let (info, work_dir) = tokio::task::spawn_blocking(move || {
                    let git = find_git(git_bin.as_deref(), &root)
                        .map_err(|e| CoreError::Internal(e.to_string()))?;
                    let (info, mgr) = locations
                        .create(git, &root, &s_short, &wt_id, None)
                        .map_err(CoreError::Internal)?;
                    let work_dir =
                        resolve_worktree_execution_dir(&root, mgr.repo_root(), &info.path);
                    Ok::<_, CoreError>((info, work_dir))
                })
                .await
                .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?
                .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?;

                let wt_record = WorktreeRecord {
                    id: info.id.clone(),
                    session_id: session_id.clone(),
                    path: info.path.to_string_lossy().into_owned(),
                    branch: info.branch,
                    base_oid: info.base_oid,
                    status: WorktreeStatus::Active,
                    created_at: now_unix_secs(),
                };
                let store_wt = Arc::clone(&self.deps.store);
                tokio::task::spawn_blocking(move || store_wt.insert_worktree(&wt_record))
                    .await
                    .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?
                    .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?;

                (work_dir, Some(info.id))
            }
        };

        let store_link = Arc::clone(&self.deps.store);
        let tid = task.id.clone();
        let sid_link = session_id.clone();
        let wt_link = worktree_id.clone();
        tokio::task::spawn_blocking(move || {
            store_link.update_task_session_and_worktree(&tid, &sid_link, wt_link.as_deref())
        })
        .await
        .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?
        .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?;

        activity::record(
            &self.deps.store,
            &session_id,
            ActivityKind::SubagentCall,
            initial_backend.as_str(),
            initial_backend,
        )
        .await;

        // Persist the initial user message so handoffs have full context.
        let store_msg = Arc::clone(&self.deps.store);
        let sid_msg = session_id.clone();
        let prompt_msg = task.prompt.clone();
        let user_msg_seq = tokio::task::spawn_blocking(move || {
            store_msg.append_event(
                &sid_msg,
                None,
                &ServerEvent::UserMessage {
                    content: prompt_msg,
                },
            )
        })
        .await
        .ok()
        .and_then(Result::ok)
        .map_or(0, |env| env.seq);

        let available = self.deps.backends.kinds();
        let mut current_backend = initial_backend;
        let mut tried: HashSet<BackendKind> = HashSet::new();
        let mut current_prompt = task.prompt.clone();
        let mut turn_seq: u64 = 0;

        loop {
            if cancel.is_cancelled() {
                return Err(TaskOutcomeError::Cancelled);
            }
            tried.insert(current_backend);
            turn_seq = turn_seq.saturating_add(1);

            let store_trust = Arc::clone(&self.deps.store);
            let ws_trust_root = task.workspace_root.clone();
            let trust = tokio::task::spawn_blocking(move || {
                WorkspaceTrust::evaluate(&store_trust, &ws_trust_root)
            })
            .await
            .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?;

            let backend: Arc<dyn AgentBackend> = if current_backend == BackendKind::Acp {
                let name = task
                    .acp_agent
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(config.acp.default_agent.as_str());
                let cfg = resolve_acp_agent_config(&config.acp, name, &trust)
                    .map_err(TaskOutcomeError::Failed)?;
                Arc::new(AcpBackend::new(cfg))
            } else {
                let Some(backend) = self.deps.backends.get(current_backend) else {
                    return Err(TaskOutcomeError::Failed(format!(
                        "backend '{}' is not registered",
                        current_backend.as_str()
                    )));
                };
                backend
            };

            let agent_id = format!("queue-{}", &Uuid::new_v4().simple().to_string()[..10]);
            let cap = AgentCapability {
                agent_id: agent_id.clone(),
                session_id: session_id.clone(),
                workspace_root: PathBuf::from(&task.workspace_root),
                worktree_path: worktree_id.as_ref().map(|_| work_dir.clone()),
                autonomy_mode: task.autonomy_mode,
                depth: 0,
                max_depth: DEFAULT_MAX_DELEGATION_DEPTH,
                enabled_plugins: HashSet::new(),
            };
            let token = self.deps.capabilities.issue(cap);
            struct TokenGuard(Arc<CapabilityRegistry>, String);
            impl Drop for TokenGuard {
                fn drop(&mut self) {
                    self.0.revoke(&self.1);
                }
            }
            let _token_guard = TokenGuard(Arc::clone(&self.deps.capabilities), agent_id);

            let mut sandbox_policy = build_queue_sandbox_policy(
                &config.sandbox,
                current_backend,
                &work_dir,
                &self.deps.state_dir,
                &task.id,
            );
            // Background tasks always run on the default account.
            apply_account(&mut sandbox_policy, &config.accounts, None);
            let bridge_url = self.deps.sandbox_network.apply_for_agent(
                &config.sandbox,
                self.deps.bridge_url.get().cloned(),
                &mut sandbox_policy,
            );
            let gate_policy = gate_sandbox_policy(&sandbox_policy);
            let bridge_endpoint = bridge_url.map(|url| BridgeEndpointConfig {
                url,
                bearer_token: token.as_str().to_string(),
            });

            let effective_mode = trust.policy.overlay.clamp(task.autonomy_mode);
            let protected_globs: Vec<String> =
                self.deps.broker.protected_globs(&trust.policy.overlay);

            let spawned_pids: Arc<std::sync::Mutex<Vec<u32>>> =
                Arc::new(std::sync::Mutex::new(Vec::new()));
            let on_spawn: zeal_agents::ChildPidCallback = {
                let slot = Arc::clone(&self.deps.child_pid_hook);
                let recorded = Arc::clone(&spawned_pids);
                Arc::new(move |pid| {
                    if let Ok(mut list) = recorded.lock() {
                        list.push(pid);
                    }
                    if let Some(cb) = slot.lock().ok().and_then(|s| s.clone()) {
                        cb(pid);
                    }
                })
            };

            let turn_req = BackendTurnRequest {
                session_id: session_id.clone(),
                workspace_root: work_dir.clone(),
                prompt: current_prompt.clone(),
                external_session_id: None,
                model: task.model.clone(),
                effort: None,
                project_config_trusted: false,
                after_tool: None,
                sandbox_policy: Some(sandbox_policy),
                protected_globs,
                turn_seq,
                allow_auto_compact: false,
                external_tools: None,
                attachments: Vec::new(),
                bridge_endpoint,
            };

            let on_permission = Permissions {
                store: self.deps.store.clone(),
                broker: Some(self.deps.broker.clone()),
                mode: effective_mode,
                policy: trust.policy.clone(),
                session_id: session_id.clone(),
                backend: current_backend,
                role: Role::Queue(self.clone()),
                root: work_dir.clone(),
                cancel: cancel.clone(),
                on_spawn: Some(on_spawn.clone()),
            }
            .callback();

            let (ev_tx, ev_rx) = mpsc::channel::<BackendEvent>(128);
            let mut ev_rx = RedactedEvents::new(ev_rx);
            let rate_limited = Arc::new(AtomicBool::new(false));
            let rl_flag = Arc::clone(&rate_limited);
            let rl_tracker = Arc::clone(&self.deps.rate_limits);
            let rl_backend = current_backend;
            let store_ev = Arc::clone(&self.deps.store);
            let write_lock = Arc::clone(&self.deps.write_lock);
            let tx_ev = self.deps.tx.clone();
            let sid_ev = session_id.clone();

            let (completed_tx, completed_rx) = oneshot::channel();
            let ledger = Ledger {
                store: Arc::clone(&self.deps.store),
                session_id: session_id.clone(),
                backend: current_backend,
                model: task.model.clone(),
                default_model: config.llm.default_model.clone(),
            };

            let requested_model = zeal_protocol::explicit_model(task.model.as_deref())
                .map(ToString::to_string)
                .or_else(|| {
                    (current_backend == BackendKind::Native)
                        .then(|| {
                            zeal_protocol::explicit_model(Some(&config.llm.default_model))
                                .map(ToString::to_string)
                        })
                        .flatten()
                });

            let forward = tokio::spawn(async move {
                let mut usage = TurnUsage::default();
                let mut last_reported_model: Option<String> = None;
                while let Some(ev) = ev_rx.recv().await {
                    activity::record_event(&store_ev, &sid_ev, rl_backend, &ev).await;
                    add_usage(&mut usage, &ev);
                    match ev {
                        BackendEvent::ModelReported(raw) => {
                            if let Some(model) =
                                crate::engine::background::sanitize_reported_model(&raw)
                                && last_reported_model.as_deref() != Some(model.as_str())
                            {
                                last_reported_model = Some(model.clone());
                                emit_session_event(
                                    &store_ev,
                                    &write_lock,
                                    &tx_ev,
                                    &sid_ev,
                                    ServerEvent::ModelReported {
                                        report: zeal_protocol::ModelReport {
                                            turn_seq: user_msg_seq,
                                            backend: rl_backend,
                                            requested: requested_model.clone(),
                                            model,
                                        },
                                    },
                                )
                                .await;
                            }
                        }
                        BackendEvent::RateLimitHit {
                            reset_at_unix,
                            message,
                        } => {
                            rl_flag.store(true, Ordering::SeqCst);
                            rl_tracker.record_rate_limit(
                                rl_backend,
                                reset_at_unix,
                                now_unix_secs(),
                            );
                            emit_session_event(
                                &store_ev,
                                &write_lock,
                                &tx_ev,
                                &sid_ev,
                                ServerEvent::RateLimitHit {
                                    backend: rl_backend,
                                    reset_at_unix,
                                    message: redact_secrets(&message),
                                },
                            )
                            .await;
                        }
                        BackendEvent::ExternalSessionId(id) if !id.is_empty() => {
                            let (store, sid) = (Arc::clone(&store_ev), sid_ev.clone());
                            let _ = tokio::task::spawn_blocking(move || {
                                store.update_external_session_id(&sid, Some(&id))
                            })
                            .await;
                        }
                        other => {
                            if let Some(event) = client_event(other) {
                                emit_session_event(&store_ev, &write_lock, &tx_ev, &sid_ev, event)
                                    .await;
                            }
                        }
                    }
                }
                ledger.record(usage, completed_rx).await;
            });

            let run_res = match self.deps.backends.use_cli(backend.kind(), cancel).await {
                Ok(_cli) => {
                    backend
                        .run_turn(
                            turn_req,
                            ev_tx,
                            on_permission,
                            Some(on_spawn),
                            cancel.clone(),
                        )
                        .await
                }
                Err(error) => {
                    // Ends the forwarder, which reads until the sender is gone.
                    drop(ev_tx);
                    Err(error)
                }
            };
            if let Some(exit_cb) = self
                .deps
                .child_pid_exit_hook
                .lock()
                .ok()
                .and_then(|s| s.clone())
                && let Ok(pids) = spawned_pids.lock()
            {
                for pid in pids.iter().copied() {
                    exit_cb(pid);
                }
            }
            let _ = completed_tx.send(run_res.is_ok());
            let _ = forward.await;

            if cancel.is_cancelled() || matches!(run_res, Err(zeal_agents::AgentError::Cancelled)) {
                return Err(TaskOutcomeError::Cancelled);
            }

            if rate_limited.load(Ordering::SeqCst) && run_res.is_err() && task.backend.is_none() {
                let max_per_backend = config.queue.max_per_backend.max(1);
                let remaining: Vec<BackendKind> = {
                    let st = self.state.lock().await;
                    available
                        .iter()
                        .copied()
                        .filter(|b| !tried.contains(b) && st.backend_slots(*b) < max_per_backend)
                        .collect()
                };
                // The current settings, because this starts work on another provider.
                let now_config = self.deps.config.current();
                if let Ok(next_backend) = self.deps.rate_limits.resolve_enabled(
                    None,
                    &remaining,
                    |kind| {
                        now_config.route_enabled(
                            kind,
                            task.model.as_deref(),
                            task.acp_agent.as_deref(),
                        )
                    },
                    now_unix_secs(),
                ) {
                    let (summary_md, handoff_events) = {
                        let _wl = self.deps.write_lock.lock().await;
                        let store_ho = Arc::clone(&self.deps.store);
                        let sid_ho = session_id.clone();
                        let wd_ho = work_dir.clone();
                        let git_ho = config.checkpoints.git_binary.clone();
                        let from_b = current_backend;
                        tokio::task::spawn_blocking(move || {
                            let Ok(session) = store_ho.get_session(&sid_ho) else {
                                return (String::new(), Vec::new());
                            };
                            let events = store_ho.events_since(&sid_ho, 0).unwrap_or_default();
                            let stat = find_git(git_ho.as_deref(), &wd_ho)
                                .ok()
                                .and_then(|git| zeal_workspace::diff_stat(&git, &wd_ho).ok());
                            let summary = build_handoff_bundle(
                                &session,
                                &events,
                                stat.as_deref(),
                                "rate limit fallback",
                            );
                            let record = HandoffRecord {
                                id: format!("ho-{}", &Uuid::new_v4().simple().to_string()[..10]),
                                session_id: sid_ho.clone(),
                                from_backend: from_b,
                                to_backend: next_backend,
                                reason: "rate limit fallback".to_string(),
                                summary_md: summary.clone(),
                                created_at: now_unix_secs(),
                            };
                            let emitted = store_ho
                                .switch_backend(&record, None, None, None, None)
                                .map(Vec::from)
                                .unwrap_or_default();
                            (summary, emitted)
                        })
                        .await
                        .unwrap_or_default()
                    };
                    for env in handoff_events {
                        let _ = self.deps.tx.send(env);
                    }

                    current_backend = next_backend;
                    if let Some(r) = self.state.lock().await.running.get_mut(&task.id) {
                        r.backend = next_backend;
                    }
                    current_prompt = format!(
                        "<handoff>\n{}\n</handoff>\n\n{}",
                        summary_md.replace("</handoff>", "< /handoff>"),
                        task.prompt
                    );
                    continue;
                }
            }

            if let Err(err) = run_res {
                return Err(TaskOutcomeError::Failed(err.to_string()));
            }

            if let Some(gate_cmd) = task
                .verification_gate
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let store_gate_trust = Arc::clone(&self.deps.store);
                let ws_gate_root = task.workspace_root.clone();
                let gate_trust = tokio::task::spawn_blocking(move || {
                    WorkspaceTrust::evaluate(&store_gate_trust, &ws_gate_root)
                })
                .await
                .map_err(|e| TaskOutcomeError::Failed(e.to_string()))?;
                if gate_trust.state != WorkspaceTrustState::Trusted {
                    return Err(TaskOutcomeError::Failed(
                        "verification_gate requires Workspace Trust (D19)".to_string(),
                    ));
                }
                let argv = parse_gate_command(gate_cmd).map_err(TaskOutcomeError::Failed)?;
                let hook = Hook {
                    stage: HookStage::OnStop,
                    source: HookSource::Project,
                    name: "verification_gate".to_string(),
                    command: argv,
                    tools: Vec::new(),
                    timeout: Duration::from_secs(300),
                    max_attempts: 1,
                };
                let gate_pids: Arc<std::sync::Mutex<Vec<u32>>> =
                    Arc::new(std::sync::Mutex::new(Vec::new()));
                let gate_on_spawn: zeal_agents::ChildPidCallback = {
                    let slot = Arc::clone(&self.deps.child_pid_hook);
                    let recorded = Arc::clone(&gate_pids);
                    Arc::new(move |pid| {
                        if let Ok(mut list) = recorded.lock() {
                            list.push(pid);
                        }
                        if let Some(cb) = slot.lock().ok().and_then(|s| s.clone()) {
                            cb(pid);
                        }
                    })
                };
                let outcome = run_hook_in(
                    &hook,
                    HookContext {
                        session_id: &session_id,
                        workspace_root: &work_dir,
                        tool: None,
                    },
                    &gate_policy,
                    Some(&gate_on_spawn),
                    cancel,
                )
                .await;
                if let Some(exit_cb) = self
                    .deps
                    .child_pid_exit_hook
                    .lock()
                    .ok()
                    .and_then(|s| s.clone())
                    && let Ok(pids) = gate_pids.lock()
                {
                    for pid in pids.iter().copied() {
                        exit_cb(pid);
                    }
                }
                emit_session_event(
                    &self.deps.store,
                    &self.deps.write_lock,
                    &self.deps.tx,
                    &session_id,
                    ServerEvent::HookCompleted {
                        stage: HookStage::OnStop,
                        hook: hook.name,
                        ok: outcome.ok,
                        detail: outcome.detail.clone(),
                    },
                )
                .await;
                if !outcome.ok {
                    return Err(TaskOutcomeError::Failed(format!(
                        "verification_gate failed: {}",
                        outcome.detail
                    )));
                }
            }

            return Ok(());
        }
    }
}

enum TaskOutcomeError {
    Cancelled,
    Failed(String),
}

async fn emit_session_event(
    store: &Arc<EventStore>,
    write_lock: &Mutex<()>,
    tx: &broadcast::Sender<EventEnvelope>,
    session_id: &str,
    event: ServerEvent,
) {
    if let Err(err) = persist_and_broadcast(store, write_lock, tx, session_id, event).await {
        warn!(session_id, error = %err, "failed to persist event");
    }
}

fn one_line_short(raw: &str) -> String {
    let first = raw.lines().next().unwrap_or(raw).trim();
    first.chars().take(60).collect()
}

/// Tokenizes a verification gate command without invoking a shell.
/// Supports single and double quotes and rejects shell chaining/redirection metacharacters.
fn parse_gate_command(raw: &str) -> Result<Vec<String>, String> {
    const FORBIDDEN: &[&str] = &["&&", "||", ";", "|", "`", "$(", ">", "<", "\n", "\r"];
    for op in FORBIDDEN {
        if raw.contains(op) {
            return Err(format!(
                "verification_gate must not contain shell operator '{op}'"
            ));
        }
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '\\' if in_double => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            other => cur.push(other),
        }
    }
    if in_single || in_double {
        return Err("verification_gate has an unterminated quote".to_string());
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    if args.is_empty() {
        return Err("verification_gate command is empty".to_string());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_bodies_hide_details_when_private_and_keys_always() {
        let body = "task-1: use sk-ant-api03-abcdefghijklmnopqrstuvwxyz";
        let shown = notification_body(&PrivacyConfig::default(), body);
        assert!(
            shown.starts_with("task-1:") && !shown.contains("abcdefghij"),
            "{shown}"
        );
        for (mode, generic_notifications) in [(true, false), (false, true)] {
            let privacy = PrivacyConfig {
                mode,
                generic_notifications,
            };
            assert_eq!(notification_body(&privacy, body), "Open Zeal for details.");
        }
    }
}
