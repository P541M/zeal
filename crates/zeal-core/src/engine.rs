pub(crate) mod background;
mod branches;
mod bridge_dispatch;
mod browser;
mod changes;
pub mod pull_requests;
mod review_dispatch;
mod settings;
mod side;
mod sign_in;
mod turn_context;

use self::bridge_dispatch::{SpawnAgentToolSet, root_capability_for_turn};
pub use self::browser::BrowserWatcher;
use self::browser::{BrowserService, BrowserToolSet};
pub use self::changes::CreateWorktreeHook;
use self::changes::WorktreeCreationState;
use self::settings::{SettingsChange, SettingsSource};
use self::side::{SideChats, SideTasks};
use self::sign_in::{PromptReply, SignInService};
use self::turn_context::{MentionPlace, MentionUse, prompt_with_blocks, without_mentions};
use crate::CoreError;
use crate::account::account_backend;
use crate::activity;
use crate::bridge::{CapabilityRegistry, InternalMcpBridge};
use crate::checkpoints::{CheckpointService, TurnGuard};
use crate::code_intel::{SymbolIndexes, is_excluded, workspace_servers};
use crate::config::{AcpSettings, LiveConfig, SandboxSettings, ZealConfig};
use crate::extensions::{Extensions, load_plugins, plugin_skill_dirs};
use crate::github::{GitHubAccountManager, GitHubTransport, ReviewCache};
use crate::handoff::{HandoffRecord, build_handoff_bundle};
use crate::health::evaluate_provider_health;
use crate::hooks::{Hook, HookContext, HookOutcome, HookSet, HookSource, run_hook};
use crate::instructions::{DisabledSkills, SkillSources, list_skills};
use crate::memory::NewMemory;
use crate::native_agent::{NativeAgentBackend, PluginSkillDirs};
use crate::orchestrator::Orchestrator;
use crate::permissions::{
    BrokerVerdict, PermissionBroker, PolicyOverlay, ToolActionKind, ToolPermissionRequest,
    canonicalize_with_ancestors, cap_autonomy_for_caller, redact_secrets,
};
use crate::pins;
use crate::providers::ProviderId;
use crate::questions::{self, LiveQuestion, LiveQuestions, Question};
use crate::queue::{EnqueueTaskRequest, NoopNotifier, Notifier, QueueDeps, TaskQueueScheduler};
use crate::recovery::{
    ClassifiedFailure, ToolEffects, classify_turn_failure, inspect_orphaned_turn,
};
use crate::review::is_address_findings_prompt;
use crate::routing::RateLimitTracker;
use crate::sandbox::{
    SANDBOX_TEMP_MAX_AGE, SandboxNetwork, apply_account, build_terminal_sandbox_policy,
    build_turn_sandbox_policy, remove_old_sandbox_temp_dirs, sandbox_temp_root,
};
use crate::side_chat::promoted_blocks;
use crate::storage::{RootUse, WorktreeUse, WorktreeUses, clean_up};
use crate::store::{
    CheckpointRecord, EventStore, NewCheckpoint, PermissionAuditRecord, SessionRecord,
    WorktreeRecord, now_unix_secs,
};
use crate::terminal::{TERMINAL_BROADCAST_CAPACITY, TerminalFollower, TerminalManager};
use crate::trust::{ProjectPolicy, WorkspaceTrust};
use crate::turn_summary::{TurnRecorder, reconcile_interrupted_summary};
use crate::turn_text::RedactedEvents;
use crate::updates::{UpdateCheck, Updates, publish};
use crate::usage::{LedgerEntry, TurnUsage};
use crate::worktree_location::{WorktreeLocations, verify_worktree_path};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use std::time::Instant;
use tokio::sync::{Mutex, OwnedRwLockReadGuard, RwLock, broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;
use zeal_agents::process::resolve_outside_workspaces;
use zeal_agents::{
    AcpAgentConfig, AcpBackend, AgentBackend, AgentError, BackendEvent, BackendPermissionQuery,
    BackendPermissionReply, BackendTurnRequest, ChildPidCallback, ClaudeCodeBackend,
    ClaudeCodeConfig, CodexBackend, CodexConfig, EchoBackend, PermissionCallback,
    ToolResultCallback, builtin_acp_presets,
};
use zeal_browser::host::ProcessCallbacks;
use zeal_browser::manager::{Launcher, ProcessLauncher};
use zeal_llm::{InMemorySecretStore, SecretStore, parse_provider_and_model};
use zeal_mcp::{Limits, ManagerHooks};
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckpointKind, ClientCommand, ClientKind, DiffHunk, DiffLine,
    DiffLineKind, EventEnvelope, FileDiff, FileDiffStatus, HookStage, MemoryChange,
    MemoryProvenance, PermissionDecision, PermissionScope, ServerEvent, SessionActivity,
    SessionSummary, TurnChangesSummary, TurnFailureKind, TurnOutcome, TurnPullRequestRef,
    TurnPullRequestSource, TurnSummary, TurnUsageSummary, WorkspaceFileEntry, WorkspaceRef,
    WorkspaceTrustState, WorktreeStatus,
};
use zeal_sandbox::SandboxPolicy;
use zeal_tools::lsp::{LspManager, LspStatus, ProcessHooks};
use zeal_workspace::{
    RestoreTarget, Snapshot, WorkspaceDiffLineKind, WorkspaceError, WorkspaceFileDiff,
    WorkspaceFileDiffStatus, WorktreeManager, apply_selected_hunks, compute_worktree_diff,
    diff_stat, find_git, leads_through_link, resolve_worktree_execution_dir, workspace_git_info,
};

/// How long deleting a session waits for its work to stop, and how often it looks.
const DELETE_WAIT: Duration = Duration::from_secs(10);
const DELETE_POLL: Duration = Duration::from_millis(20);

/// Default capacity of the live event broadcast channel.
const BROADCAST_CAPACITY: usize = 1024;

/// Capacity of the per-turn backend event stream channel.
const TURN_EVENT_CAPACITY: usize = 256;

/// Longest transcript given to an external CLI after a rewind.
const MAX_SEED_CHARS: usize = 24_000;

/// Registry mapping [`BackendKind`] values to concrete [`AgentBackend`] instances.
#[derive(Default)]
pub struct BackendRegistry {
    backends: HashMap<BackendKind, Arc<dyn AgentBackend>>,
    symbol_indexes: Arc<SymbolIndexes>,
    plugin_skills: PluginSkillDirs,
    cli_locks: Arc<CliLocks>,
}

/// One lock per CLI: turns and probes read, an install or update writes.
#[derive(Default)]
pub(crate) struct CliLocks {
    claude: Arc<RwLock<()>>,
    codex: Arc<RwLock<()>>,
}

impl CliLocks {
    fn get(&self, backend: BackendKind) -> Option<&Arc<RwLock<()>>> {
        match backend {
            BackendKind::Claude => Some(&self.claude),
            BackendKind::Codex => Some(&self.codex),
            _ => None,
        }
    }

    /// Holds the CLI of `backend` unchanged until the guard is dropped. Waits
    /// for a running install or update, unless `cancel` fires first.
    async fn acquire(
        &self,
        backend: BackendKind,
        cancel: &CancellationToken,
    ) -> Result<Option<OwnedRwLockReadGuard<()>>, zeal_agents::AgentError> {
        let Some(lock) = self.get(backend) else {
            return Ok(None);
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(zeal_agents::AgentError::Cancelled),
            guard = Arc::clone(lock).read_owned() => Ok(Some(guard)),
        }
    }
}

/// The program set as `[claude] binary` or `[codex] binary`, if any.
///
/// A turn runs in the workspace, so a relative path could start a file from the
/// repository. Sign-in refuses the same programs.
fn custom_turn_program(
    settings: &ZealConfig,
    backend: BackendKind,
    workspace_root: &PathBuf,
) -> Result<Option<PathBuf>, AgentError> {
    let Some(binary) = settings.custom_cli_binary(backend) else {
        return Ok(None);
    };
    resolve_outside_workspaces(Path::new(binary), std::slice::from_ref(workspace_root))
        .map(Some)
        .map_err(|err| AgentError::SpawnFailed(format!("failed to spawn '{binary}': {err}")))
}

/// Runs each turn with the current `[claude]` settings.
struct ConfiguredClaude {
    config: LiveConfig,
    base: ClaudeCodeConfig,
}

impl AgentBackend for ConfiguredClaude {
    fn kind(&self) -> BackendKind {
        BackendKind::Claude
    }

    fn for_config_dir(&self, dir: &Path) -> Option<Arc<dyn AgentBackend>> {
        let mut base = self.base.clone();
        base.config_dir = Some(dir.to_path_buf());
        Some(Arc::new(Self {
            config: self.config.clone(),
            base,
        }))
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let settings = self.config.current();
        let mut config = self.base.clone();
        Box::pin(async move {
            if let Some(program) =
                custom_turn_program(&settings, BackendKind::Claude, &req.workspace_root)?
            {
                config.binary = program;
            }
            ClaudeCodeBackend::new(config)
                .run_turn(req, event_tx, on_permission, on_spawn, cancel)
                .await
        })
    }
}

/// Runs each turn with the current `[codex]` settings.
struct ConfiguredCodex {
    config: LiveConfig,
    base: CodexConfig,
}

impl AgentBackend for ConfiguredCodex {
    fn kind(&self) -> BackendKind {
        BackendKind::Codex
    }

    fn for_config_dir(&self, dir: &Path) -> Option<Arc<dyn AgentBackend>> {
        let mut base = self.base.clone();
        base.config_dir = Some(dir.to_path_buf());
        Some(Arc::new(Self {
            config: self.config.clone(),
            base,
        }))
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let settings = self.config.current();
        let mut config = self.base.clone();
        config
            .extra_args
            .extend(settings.codex.extra_args.iter().cloned());
        Box::pin(async move {
            if let Some(program) =
                custom_turn_program(&settings, BackendKind::Codex, &req.workspace_root)?
            {
                config.binary = program;
            }
            CodexBackend::new(config)
                .run_turn(req, event_tx, on_permission, on_spawn, cancel)
                .await
        })
    }
}

impl BackendRegistry {
    /// Every run of a CLI backend holds this, so no install or update can change
    /// the CLI under it.
    pub(crate) async fn use_cli(
        &self,
        backend: BackendKind,
        cancel: &CancellationToken,
    ) -> Result<Option<OwnedRwLockReadGuard<()>>, zeal_agents::AgentError> {
        self.cli_locks.acquire(backend, cancel).await
    }

    /// Creates an empty [`BackendRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            backends: HashMap::new(),
            symbol_indexes: Arc::new(SymbolIndexes::default()),
            plugin_skills: PluginSkillDirs::default(),
            cli_locks: Arc::default(),
        }
    }

    /// Creates a registry pre-populated with [`NativeAgentBackend`],
    /// [`ClaudeCodeBackend`], [`CodexBackend`], and [`EchoBackend`]. They follow changes of
    /// `config`, whose `[claude]` and `[codex]` sections apply on top of `claude_config`
    /// and `codex_config`.
    #[must_use]
    pub fn default_all(
        store: Arc<EventStore>,
        config: &LiveConfig,
        config_dir: PathBuf,
        claude_config: ClaudeCodeConfig,
        codex_config: CodexConfig,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        let mut reg = Self::new();
        let current = config.current();
        reg.set_plugin_skills(plugin_skill_dirs(&load_plugins(&current, &config_dir)));
        reg.register(Arc::new(
            NativeAgentBackend::new(store, current.llm.clone(), config_dir, secrets)
                .with_live_config(config.clone(), Arc::clone(&reg.plugin_skills))
                .with_symbol_indexes(Arc::clone(&reg.symbol_indexes)),
        ));
        reg.register(Arc::new(ConfiguredClaude {
            config: config.clone(),
            base: claude_config,
        }));
        reg.register(Arc::new(ConfiguredCodex {
            config: config.clone(),
            base: codex_config,
        }));
        reg.register(Arc::new(EchoBackend::new()));
        reg
    }

    fn set_plugin_skills(&self, dirs: Vec<(String, PathBuf)>) {
        *self
            .plugin_skills
            .write()
            .unwrap_or_else(PoisonError::into_inner) = dirs;
    }

    /// Returns the shared workspace symbol index cache.
    #[must_use]
    pub(crate) fn symbol_indexes(&self) -> Arc<SymbolIndexes> {
        Arc::clone(&self.symbol_indexes)
    }

    /// Creates a registry pre-populated with [`ClaudeCodeBackend`] and [`EchoBackend`].
    #[must_use]
    pub fn default_with_claude_and_echo(claude_config: ClaudeCodeConfig) -> Self {
        let mut reg = Self::new();
        reg.register(Arc::new(ClaudeCodeBackend::new(claude_config)));
        reg.register(Arc::new(EchoBackend::new()));
        reg
    }

    /// Creates a registry containing only [`EchoBackend`].
    #[must_use]
    pub fn echo_only() -> Self {
        let mut reg = Self::new();
        reg.register(Arc::new(EchoBackend::new()));
        reg
    }

    /// Registers a backend implementation under its [`AgentBackend::kind`].
    pub fn register(&mut self, backend: Arc<dyn AgentBackend>) {
        self.backends.insert(backend.kind(), backend);
    }

    /// Looks up the registered backend for `kind`.
    #[must_use]
    pub fn get(&self, kind: BackendKind) -> Option<Arc<dyn AgentBackend>> {
        self.backends.get(&kind).cloned()
    }

    /// Returns all registered [`BackendKind`] keys in deterministic order.
    #[must_use]
    pub fn kinds(&self) -> Vec<BackendKind> {
        let mut keys: Vec<BackendKind> = self.backends.keys().copied().collect();
        keys.sort_by_key(|k| match k {
            BackendKind::Claude => 0,
            BackendKind::Codex => 1,
            BackendKind::Native => 2,
            BackendKind::Acp => 3,
            BackendKind::Echo => 4,
        });
        keys
    }
}

/// Result of executing a [`ClientCommand`] against [`CoreEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum CommandOutcome {
    Accepted {
        session_id: Option<String>,
    },
    Replay {
        session_id: String,
        events: Vec<EventEnvelope>,
    },
    Sessions(Vec<SessionSummary>),
    /// Reply sent only to the requesting client, never persisted or broadcast.
    Direct(ServerEvent),
    Rejected {
        reason: String,
    },
}

/// Handles shared by a session worker and the callbacks of its turns.
#[derive(Clone)]
struct EngineShared {
    store: Arc<EventStore>,
    write_lock: Arc<Mutex<()>>,
    tx: broadcast::Sender<EventEnvelope>,
    broker: Arc<PermissionBroker>,
    pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
    session_activity: Arc<SessionActivityState>,
    child_pid_hook: Arc<std::sync::Mutex<Option<ChildPidCallback>>>,
    child_pid_exit_hook: Arc<std::sync::Mutex<Option<ChildPidCallback>>>,
    checkpoints: Option<Arc<CheckpointService>>,
    /// Directory of the user's own `hooks.toml`.
    hooks_dir: Option<PathBuf>,
    state_dir: PathBuf,
    /// Settings of the turn that uses these handles, see [`Self::for_next_turn`].
    config: Arc<ZealConfig>,
    live_config: LiveConfig,
    rate_limits: Arc<RateLimitTracker>,
    lsp: Option<Arc<LspManager>>,
    extensions: Option<Arc<Extensions>>,
    symbols: Arc<SymbolIndexes>,
    capabilities: Arc<CapabilityRegistry>,
    orchestrator: Arc<Orchestrator>,
    sandbox_network: Arc<SandboxNetwork>,
    bridge_url: Arc<tokio::sync::OnceCell<String>>,
    browser: Option<Arc<BrowserService>>,
    sign_in: Option<Arc<SignInService>>,
    settings_change: Option<SettingsChange>,
    /// Running turns of external agents by the agent id of their bridge token.
    browser_turns: BrowserTurns,
    live_questions: LiveQuestions,
    queue: Arc<TaskQueueScheduler>,
}

/// See `EngineShared::browser_turns`.
type BrowserTurns = Arc<std::sync::Mutex<HashMap<String, Arc<TurnScope>>>>;

impl EngineShared {
    /// The same handles with the current settings, which the turn keeps to its end.
    fn for_next_turn(&self) -> Self {
        Self {
            config: self.live_config.current(),
            ..self.clone()
        }
    }

    /// The PID hooks that are installed now.
    fn pid_hooks(&self) -> (PidCallback, PidCallback) {
        (
            forward_pid(&self.child_pid_hook),
            forward_pid(&self.child_pid_exit_hook),
        )
    }

    /// See [`questions::ask`]. The question is open until the result is dropped.
    async fn ask_permission(&self, question: Question) -> Option<LiveQuestion> {
        self.queue.notify_approval(&question.summary);
        questions::ask(
            &self.store,
            &self.write_lock,
            &self.tx,
            &self.live_questions,
            question,
        )
        .await
    }

    /// The checkpoint service, if checkpoints are on.
    fn checkpoints(&self) -> Option<&Arc<CheckpointService>> {
        self.checkpoints
            .as_ref()
            .filter(|_| self.config.checkpoints.enabled)
    }

    /// Records the cooldown of `backend` and tells the clients.
    async fn report_rate_limit(
        &self,
        session_id: &str,
        backend: BackendKind,
        account: Option<&str>,
        reset_at_unix: Option<i64>,
        message: &str,
    ) {
        self.emit(
            session_id,
            ServerEvent::RateLimitHit {
                backend,
                reset_at_unix,
                message: redact_secrets(message),
            },
        )
        .await;
        let now = now_unix_secs();
        // The limit of a named account must not hold back the other accounts.
        match (account, &self.sign_in) {
            (Some(dir), Some(sign_in)) => sign_in.record_rate_limit(backend, dir, reset_at_unix),
            (Some(_), None) => {}
            (None, _) => self
                .rate_limits
                .record_rate_limit(backend, reset_at_unix, now),
        }
        // Clients replace their whole list, so it has to be complete. It is not
        // stored: a replay would bring back an old sign-in state.
        if let Some(sign_in) = &self.sign_in {
            let secrets = self.settings_change.as_ref().map(|sc| sc.source.secrets());
            sign_in.broadcast_health(secrets).await;
            return;
        }
        let config = self.live_config.current();
        let rate_limits = Arc::clone(&self.rate_limits);
        let probe_dir = self.state_dir.clone();
        let providers = blocking(move || {
            Ok(evaluate_provider_health(
                &config,
                BackendKind::Native,
                None,
                &rate_limits,
                &probe_dir,
                now,
            ))
        })
        .await;
        if let Ok(providers) = providers {
            let _ = self.tx.send(sign_in::health_event(providers));
        }
    }

    /// Runs a store operation that appends an event, then broadcasts that event.
    /// `None` means the operation decided not to record anything.
    async fn commit<T, F>(&self, op: F) -> Result<Option<T>, CoreError>
    where
        T: Send + 'static,
        F: FnOnce(&EventStore) -> Result<Option<(T, EventEnvelope)>, CoreError> + Send + 'static,
    {
        let _guard = self.write_lock.lock().await;
        let store = Arc::clone(&self.store);
        let Some((value, envelope)) = blocking(move || op(&store)).await? else {
            return Ok(None);
        };
        let _ = self.tx.send(envelope);
        Ok(Some(value))
    }

    /// Snapshots the workspace and records a checkpoint.
    ///
    /// A `PreShell` checkpoint is not recorded if no file changed since the latest
    /// checkpoint, because rewinding to that one restores the same files.
    async fn take_checkpoint(
        &self,
        service: &Arc<CheckpointService>,
        request: CheckpointRequest,
    ) -> Result<(Snapshot, Option<CheckpointRecord>), String> {
        let service = Arc::clone(service);
        let CheckpointRequest {
            session_id,
            workspace_root,
            turn_seq,
            kind,
            summary,
            protected_globs,
        } = request;
        let mut protected_globs = protected_globs;
        protected_globs.sort();
        protected_globs.dedup();
        let snapshot_globs = protected_globs.clone();
        let message = format!("zeal {kind:?} checkpoint");
        let snapshot_task = tokio::task::spawn_blocking(move || {
            let repo = service.repo(&workspace_root)?;
            let snapshot = repo.snapshot(&message, &snapshot_globs)?;
            Ok::<_, WorkspaceError>((snapshot, repo.shadow_dir().to_string_lossy().into_owned()))
        });
        let (snapshot, shadow_repo_path) = snapshot_task
            .await
            .map_err(|err| format!("checkpoint task failed: {err}"))?
            .map_err(|err| err.to_string())?;

        let recorded = snapshot.clone();
        let mut skipped_paths: Vec<String> =
            recorded.skipped.iter().map(|s| s.path.clone()).collect();
        skipped_paths.sort();
        skipped_paths.dedup();
        let record = self
            .commit(move |store| {
                if kind == CheckpointKind::PreShell
                    && store
                        .list_checkpoints(&session_id)?
                        .first()
                        .is_some_and(|latest| {
                            latest.tree_oid == recorded.tree_oid
                                && latest.skipped_paths == skipped_paths
                                && latest.protected_globs == protected_globs
                        })
                {
                    return Ok(None);
                }
                store
                    .insert_checkpoint(&NewCheckpoint {
                        session_id: &session_id,
                        turn_seq,
                        kind,
                        shadow_repo_path: &shadow_repo_path,
                        shadow_commit_oid: &recorded.commit_oid,
                        tree_oid: &recorded.tree_oid,
                        skipped_files: u32::try_from(recorded.skipped.len()).unwrap_or(u32::MAX),
                        skipped_paths: &skipped_paths,
                        protected_globs: &protected_globs,
                        summary: &summary,
                    })
                    .map(Some)
            })
            .await
            .map_err(|err| err.to_string())?;
        Ok((snapshot, record))
    }

    /// Restores files and conversation to a checkpoint of the session.
    ///
    /// Order matters: safety checkpoint, files, conversation. Each step either
    /// completes or leaves the previous state in place.
    async fn rewind(
        &self,
        service: &Arc<CheckpointService>,
        session_id: &str,
        checkpoint_id: &str,
    ) -> Result<(), String> {
        let store = Arc::clone(&self.store);
        let claims = Arc::clone(service);
        let (sid, cid) = (session_id.to_string(), checkpoint_id.to_string());
        let (guard, session, latest_globs, target, trust) = blocking(move || {
            let session = store.get_session(&sid)?;
            // Claimed before anything is read, so no turn can change it afterwards.
            let guard = claims.try_begin_rewind(&session.workspace_root);
            let checkpoints = store.list_checkpoints(&sid)?;
            let latest_globs = store.latest_workspace_protected_globs(&session.workspace_root)?;
            let target = checkpoints.into_iter().find(|c| c.id == cid);
            let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
            Ok((guard, session, latest_globs, target, trust))
        })
        .await
        .map_err(|err| err.to_string())?;
        let _guard = guard
            .ok_or("a turn is running or queued in this workspace; cancel it before rewinding")?;
        let target = target.ok_or("unknown checkpoint for this session")?;
        let protected_globs = workspace_globs(&self.broker, &trust, latest_globs);

        let (safety_snapshot, safety) = self
            .take_checkpoint(
                service,
                CheckpointRequest {
                    session_id: session_id.to_string(),
                    workspace_root: session.workspace_root.clone(),
                    turn_seq: 0,
                    kind: CheckpointKind::Safety,
                    summary: format!("Undo rewind to: {}", target.summary),
                    protected_globs: protected_globs.clone(),
                },
            )
            .await
            .map_err(|reason| format!("nothing was changed: no safety checkpoint: {reason}"))?;
        let safety = safety.ok_or("safety checkpoint was not recorded")?;

        // The restored files may contain settings that a running server would act on, and a
        // server may keep files open.
        let mcp_pause = match &self.extensions {
            Some(extensions) => {
                let pause = extensions.pause(Path::new(&session.workspace_root)).await;
                if !pause.all_stopped() {
                    return Err(
                        "nothing was changed: an MCP server of this workspace did not stop; try again"
                            .to_string(),
                    );
                }
                Some(pause)
            }
            None => None,
        };
        let lsp_pause = match &self.lsp {
            Some(lsp) => Some(lsp.pause(Path::new(&session.workspace_root)).await),
            None => None,
        };
        let pause = (mcp_pause, lsp_pause);
        let files = Arc::clone(service);
        let root = session.workspace_root.clone();
        let commit = target.shadow_commit_oid.clone();
        let target_skipped = target.skipped_paths.clone();
        let target_globs = target.protected_globs.clone();
        let (restored, pause) = tokio::task::spawn_blocking(move || {
            let restored = files.repo(&root).and_then(|repo| {
                repo.restore(
                    &safety_snapshot,
                    &RestoreTarget {
                        commit_oid: &commit,
                        skipped_paths: &target_skipped,
                        protected_globs: &target_globs,
                    },
                    &protected_globs,
                )
            });
            (restored.map(|report| (report, protected_globs)), pause)
        })
        .await
        .map_err(|err| format!("rewind task failed: {err}"))?;
        let (report, protected_globs) = restored.map_err(|err| match err {
            WorkspaceError::RestoreFailed {
                path,
                detail,
                rolled_back: false,
                ..
            } => format!(
                "restore failed at '{path}': {detail} (some files could not be put back; \
                 the content is in safety checkpoint '{}')",
                safety.id
            ),
            other => other.to_string(),
        })?;

        let count = |files: &[String]| u32::try_from(files.len()).unwrap_or(u32::MAX);
        let event = ServerEvent::CheckpointRestored {
            checkpoint_id: target.id.clone(),
            safety_checkpoint_id: safety.id.clone(),
            restored_files: count(&report.restored),
            deleted_files: count(&report.deleted),
            skipped: report.skipped,
        };
        let safety_commit = safety.shadow_commit_oid.clone();
        let safety_skipped = safety.skipped_paths.clone();
        let safety_globs = safety.protected_globs.clone();
        let recorded = self
            .commit(move |store| {
                store
                    .rewind_session(&target, &safety, &event)
                    .map(|envelope| Some(((), envelope)))
            })
            .await;
        if let Err(err) = recorded {
            // Files and conversation must not diverge.
            let files = Arc::clone(service);
            let root = session.workspace_root;
            let undone = tokio::task::spawn_blocking(move || {
                let _pause = pause;
                let repo = files.repo(&root)?;
                let current = repo.snapshot("zeal rewind rollback", &protected_globs)?;
                repo.restore(
                    &current,
                    &RestoreTarget {
                        commit_oid: &safety_commit,
                        skipped_paths: &safety_skipped,
                        protected_globs: &safety_globs,
                    },
                    &protected_globs,
                )
            })
            .await;
            let outcome = match undone {
                Ok(Ok(_)) => "files were put back",
                _ => "files could not be put back; rewind to the safety checkpoint",
            };
            return Err(format!("could not record the rewind ({err}); {outcome}"));
        }
        Ok(())
    }

    /// Takes the checkpoint before a shell command. Returns the reason if there is
    /// no checkpoint, after reporting it to clients.
    async fn checkpoint_before_shell(&self, scope: &TurnScope, command: &str) -> Option<String> {
        let service = self.checkpoints()?;
        let request = scope.checkpoint(CheckpointKind::PreShell, one_line(command));
        match self.take_checkpoint(service, request).await {
            Ok((_, Some(rec))) => {
                if let Ok(mut recorder) = scope.recorder.lock() {
                    recorder.record_pre_shell_checkpoint(rec.id);
                }
                None
            }
            Ok((_, None)) => None,
            Err(err) => {
                let reason = redact_secrets(&err);
                self.emit(
                    &scope.session_id,
                    ServerEvent::CheckpointFailed {
                        kind: CheckpointKind::PreShell,
                        reason: reason.clone(),
                    },
                )
                .await;
                Some(reason)
            }
        }
    }

    /// Runs one hook. Every failure is reported to clients, and so is every completed
    /// `post_edit` and `on_stop` hook; a passing `pre_tool` hook would only be noise.
    async fn run_scoped_hook(
        &self,
        scope: &TurnScope,
        hook: &Hook,
        tool: Option<(&str, &serde_json::Value)>,
    ) -> HookOutcome {
        let context = HookContext {
            session_id: &scope.session_id,
            workspace_root: &scope.workspace_root,
            tool,
        };
        let outcome = run_hook(hook, context, Some(&scope.on_spawn), &scope.cancel).await;
        if let Ok(mut recorder) = scope.recorder.lock() {
            recorder.record_hook_completed(hook, outcome.ok, scope.cancel.is_cancelled());
        }
        if !outcome.ok || hook.stage != HookStage::PreTool {
            self.emit(
                &scope.session_id,
                ServerEvent::HookCompleted {
                    stage: hook.stage,
                    hook: hook.name.clone(),
                    ok: outcome.ok,
                    detail: outcome.detail.clone(),
                },
            )
            .await;
        }
        outcome
    }

    /// Runs the `pre_tool` hooks for a call the broker did not deny. The first hook
    /// that does not exit with 0 denies the call. A passing hook approves nothing.
    async fn denied_by_hook(
        &self,
        scope: &TurnScope,
        action: ToolActionKind,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> Option<BrokerVerdict> {
        for hook in scope.hooks_for(HookStage::PreTool, action, tool_name) {
            let outcome = self
                .run_scoped_hook(scope, hook, Some((tool_name, input)))
                .await;
            if !outcome.ok {
                return Some(BrokerVerdict::Deny {
                    reason: format!("blocked by hook '{}': {}", hook.name, outcome.detail),
                    rule_matched: format!("hook:{}", hook.name),
                });
            }
        }
        None
    }

    /// Runs the `post_edit` hooks after a successful edit and returns what the model
    /// should know about failures.
    async fn run_post_edit_hooks(
        &self,
        scope: &TurnScope,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> Option<String> {
        let file_key = post_edit_file_key(input);
        let mut notes = Vec::new();
        for hook in scope.hooks_for(HookStage::PostEdit, ToolActionKind::Edit, tool_name) {
            let outcome = self
                .run_scoped_hook(scope, hook, Some((tool_name, input)))
                .await;
            let key = (hook.source, hook.name.clone(), file_key.clone());
            let mut failures = scope.post_edit_failures.lock().await;
            if outcome.ok {
                failures.remove(&key);
            } else {
                let note = format!("Hook '{}' failed: {}", hook.name, outcome.detail);
                failures.insert(key, note.clone());
                notes.push(note);
            }
        }
        (!notes.is_empty()).then(|| notes.join("\n\n"))
    }

    /// Runs the `on_stop` hooks in order until one fails. Returns that hook and the
    /// prompt that tells the agent about it.
    async fn first_failed_gate<'a>(&self, scope: &'a TurnScope) -> Option<(&'a Hook, String)> {
        let mode = scope.policy.overlay.clamp(scope.autonomy_mode);
        if mode == AutonomyMode::Plan || !scope.used_tools.load(Ordering::Relaxed) {
            return None;
        }
        for hook in scope.hooks.stage(HookStage::OnStop) {
            if scope.cancel.is_cancelled() {
                return None;
            }
            let outcome = self.run_scoped_hook(scope, hook, None).await;
            if outcome.ok {
                continue;
            }
            let mut feedback = format!(
                "The verification hook '{}' failed, so the task is not complete. Fix the \
                 cause, then finish.\n\n{}",
                hook.name, outcome.detail
            );
            let delivered = std::mem::take(&mut *scope.post_edit_failures.lock().await);
            for note in delivered.into_values() {
                feedback.push_str("\n\n");
                feedback.push_str(&note);
            }
            return Some((hook, feedback));
        }
        None
    }

    /// Returns `true` when language servers are active for this turn.
    fn lsp_active(&self, scope: &TurnScope) -> Option<&Arc<LspManager>> {
        if scope.backend_name != BackendKind::Native.as_str() {
            return None;
        }
        if scope.policy.overlay.clamp(scope.autonomy_mode) == AutonomyMode::Plan {
            return None;
        }
        self.lsp.as_ref()
    }

    /// Runs before an allowed tool executes: stops a static-profile server if
    /// an edit targets a blocker file, or pre-opens the file.
    async fn lsp_before_tool(&self, scope: &TurnScope, action: ToolActionKind, paths: &[PathBuf]) {
        if action != ToolActionKind::Edit {
            return;
        }
        let Some(lsp) = self.lsp_active(scope) else {
            return;
        };
        for path in paths {
            lsp.before_edit(&scope.workspace_root, path).await;
        }
    }

    /// Runs after a successful tool call: opens read files or collects bounded
    /// diagnostics for edited files.
    async fn lsp_after_tool(
        &self,
        scope: &TurnScope,
        action: ToolActionKind,
        paths: &[PathBuf],
    ) -> Option<String> {
        let lsp = self.lsp_active(scope)?;
        match action {
            ToolActionKind::Read => {
                for path in paths {
                    lsp.open(&scope.workspace_root, path);
                }
                None
            }
            ToolActionKind::Edit => {
                let wait = Duration::from_millis(self.config.lsp.wait_ms.min(5_000));
                let mut notes = Vec::new();
                for path in paths {
                    let report = tokio::select! {
                        biased;
                        () = scope.cancel.cancelled() => return None,
                        rep = lsp.after_edit(&scope.workspace_root, path, wait) => rep,
                    };
                    let Some(report) = report else {
                        continue;
                    };
                    let rendered = redact_secrets(&report.render(&scope.workspace_root));
                    if matches!(report.status, LspStatus::Unavailable(_)) {
                        let mut seen = scope.lsp_notes.lock().await;
                        if seen.insert(rendered.clone()) {
                            notes.push(rendered);
                        }
                    } else {
                        notes.push(rendered);
                    }
                }
                (!notes.is_empty()).then(|| notes.join("\n"))
            }
            _ => None,
        }
    }

    /// Waits up to `final_wait_ms` for unreported language server errors at the
    /// end of a turn that edited files.
    async fn lsp_final_feedback(&self, scope: &TurnScope) -> Option<String> {
        if !scope.edited_files.load(Ordering::Relaxed) {
            return None;
        }
        let lsp = self.lsp_active(scope)?;
        let wait = Duration::from_millis(self.config.lsp.final_wait_ms.min(30_000));
        let reports = tokio::select! {
            biased;
            () = scope.cancel.cancelled() => return None,
            reps = lsp.unreported_errors(&scope.workspace_root, wait) => reps,
        };
        let compared = reports.iter().all(|report| report.compared);
        let rendered: Vec<String> = reports
            .into_iter()
            .filter(|r| !r.new.is_empty())
            .map(|r| redact_secrets(&r.render(&scope.workspace_root)))
            .collect();
        if rendered.is_empty() {
            return None;
        }
        // Without an earlier state, the agent must not "fix" errors of the user.
        let request = if compared {
            "The language server reports errors that your last edits introduced. Fix them, then finish."
        } else {
            "The language server reports errors. It has no earlier state of some of these files, so errors may have existed before your edits. Fix only those that your edits caused, then finish."
        };
        Some(format!("{request}\n\n{}", rendered.join("\n\n")))
    }

    /// Persists and broadcasts `event`. A storage failure is logged, not returned,
    /// because a turn must still finish and release its resources.
    async fn emit(&self, session_id: &str, event: ServerEvent) {
        if let Err(err) =
            persist_and_broadcast(&self.store, &self.write_lock, &self.tx, session_id, event).await
        {
            warn!(session_id, error = %err, "failed to persist event");
        }
    }

    /// Persists `ToolCallCompleted` and its optional `tool_call_details` row before
    /// broadcasting the event so clients immediately requesting `GetToolCallOutput`
    /// never race against detail persistence.
    async fn emit_tool_completed_with_detail(
        &self,
        session_id: &str,
        call_id: &str,
        event: ServerEvent,
        detail: Option<PendingToolDetail>,
    ) {
        let _guard = self.write_lock.lock().await;
        let store = Arc::clone(&self.store);
        let sid = session_id.to_string();
        let cid = call_id.to_string();
        let res = tokio::task::spawn_blocking(move || {
            let env = store.append_event(&sid, None, &event)?;
            if let Some(d) = detail {
                let retained_bytes = d.output_text.len() as u64;
                let _ = store.upsert_tool_call_detail(&crate::store::NewToolCallDetail {
                    session_id: &sid,
                    call_id: &cid,
                    seq: env.seq,
                    target: d.target.as_deref(),
                    detail: d.detail_text.as_deref(),
                    output_text: &d.output_text,
                    retained_bytes,
                    total_bytes: d.total_bytes.max(retained_bytes),
                    truncated_at_capture: d.truncated_at_capture,
                });
            }
            Ok::<EventEnvelope, CoreError>(env)
        })
        .await;
        match res {
            Ok(Ok(env)) => {
                let _ = self.tx.send(env);
            }
            Ok(Err(err)) => {
                warn!(session_id, error = %err, "failed to persist tool completion");
            }
            Err(err) => {
                warn!(session_id, error = %err, "tool completion blocking task failed");
            }
        }
    }
}

struct PendingToolDetail {
    target: Option<String>,
    detail_text: Option<String>,
    output_text: String,
    total_bytes: u64,
    truncated_at_capture: bool,
}

/// Globs of the user and of the project. A restricted project keeps those it had before.
fn workspace_globs(
    broker: &PermissionBroker,
    trust: &WorkspaceTrust,
    latest_globs: Vec<String>,
) -> Vec<String> {
    let mut globs: Vec<String> = broker.protected_globs(&trust.policy.overlay);
    if trust.state.is_restricted() {
        globs.extend(latest_globs);
    }
    globs.sort();
    globs.dedup();
    globs
}

fn current_hostname() -> String {
    #[cfg(windows)]
    {
        if let Ok(name) = std::env::var("COMPUTERNAME") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(name) = std::env::var("HOSTNAME") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Ok(name) = std::fs::read_to_string("/etc/hostname") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Ok(output) = std::process::Command::new("scutil")
                .args(["--get", "LocalHostName"])
                .output()
                && output.status.success()
            {
                let trimmed = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !trimmed.is_empty() {
                    return trimmed;
                }
            }
        }
    }
    "localhost".to_string()
}

fn lsp_idle_stop(config: &ZealConfig) -> Duration {
    // At most a day; a huge value would overflow the timer.
    Duration::from_secs(config.lsp.idle_stop_secs.min(86_400))
}

/// Runs a blocking store or filesystem operation off the async runtime.
async fn blocking<T, F>(op: F) -> Result<T, CoreError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, CoreError> + Send + 'static,
{
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))?
}

fn post_edit_file_key(input: &serde_json::Value) -> String {
    for key in ["file_path", "path", "notebook_path", "summary"] {
        if let Some(val) = input.get(key).and_then(serde_json::Value::as_str)
            && !val.is_empty()
        {
            return val.to_string();
        }
    }
    String::new()
}

/// First line of `text`, redacted and short enough for a list entry.
fn one_line(text: &str) -> String {
    let redacted = redact_secrets(text);
    let line = redacted.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() <= 80 {
        return line.to_string();
    }
    let head: String = line.chars().take(79).collect();
    format!("{head}…")
}

struct CheckpointRequest {
    session_id: String,
    workspace_root: String,
    turn_seq: u64,
    kind: CheckpointKind,
    summary: String,
    protected_globs: Vec<String>,
}

/// Fixed facts about the running turn that permission decisions depend on.
struct TurnScope {
    /// CLI account folder of this turn, or `None` for the default account.
    account: Option<String>,
    session_id: String,
    /// Where the turn works, which can be a worktree.
    workspace_root: PathBuf,
    /// Workspace of the session, which trust and the servers of the project belong to.
    session_root: PathBuf,
    backend: BackendKind,
    backend_name: String,
    /// Normalized model requested for this turn (`None` for CLI provider default).
    requested_model: Option<String>,
    autonomy_mode: AutonomyMode,
    /// Parsed once at turn start, so edits to `.zeal/` never affect a running turn.
    policy: ProjectPolicy,
    /// Bundle hash evaluated at turn start, used to detect mid-turn config changes
    /// before relaunching a CLI in the `on_stop` gate (§4.7).
    initial_bundle_sha256: Option<String>,
    /// The same for the configuration in the worktree of the turn, if it has one. A CLI
    /// loads that one, and an agent can write to it.
    initial_worktree_sha256: Option<String>,
    /// Sequence number of the user message that started the turn.
    turn_seq: u64,
    /// User and project globs that must not enter a checkpoint.
    protected_globs: Vec<String>,
    /// The user's hooks, then those of a trusted project.
    hooks: HookSet,
    /// Set once the agent uses a tool that can change something. Turns that only read
    /// or talk are not verified.
    used_tools: AtomicBool,
    /// Set once a successful edit tool runs during this turn.
    edited_files: AtomicBool,
    /// Deduplicates `Unavailable` language server notes within a single turn.
    lsp_notes: Mutex<HashSet<String>>,
    /// Latest failure of each `post_edit` hook, keyed by `(source, hook name, file)`.
    post_edit_failures: Mutex<BTreeMap<(HookSource, String, String), String>>,
    /// Registers a child process so it cannot use privileged commands (D18).
    on_spawn: ChildPidCallback,
    cancel: CancellationToken,
    /// Shell commands that already passed through the permission callback. The lock
    /// is held while snapshotting, so the late fallback for commands an external
    /// CLI runs without asking can never record a state from after a command.
    prompted_commands: Mutex<HashSet<String>>,
    /// Aggregated token/cost usage across all backend steps and gate retries in this turn.
    usage: std::sync::Mutex<TurnUsage>,
    /// Tool names recently denied by the permission broker during this turn (used to
    /// upgrade external CLI `is_error` completions to `ToolCallStatus::Denied`).
    denied_tools: std::sync::Mutex<Vec<String>>,
    /// Execution-evidence-only recorder for the end-of-turn summary.
    recorder: std::sync::Mutex<TurnRecorder>,
    /// Set once the agent wrote a part of its reply.
    has_partial_output: AtomicBool,
    /// Limit that the provider reported, with its reset time if known. Cleared when the
    /// provider sends output again.
    rate_limit: std::sync::Mutex<Option<Option<i64>>>,
    timings: std::sync::Mutex<TurnTimings>,
}

/// Where the wait for a turn goes, for the `turn timing` log line. It holds only clock
/// readings, and each mark keeps its first value because a hook can run the backend again.
#[derive(Clone, Copy)]
struct TurnTimings {
    received: Instant,
    started: Instant,
    checkpointed: Option<Instant>,
    backend_started: Option<Instant>,
    first_event: Option<Instant>,
    first_text: Option<Instant>,
}

impl TurnScope {
    fn mark(&self, set: impl FnOnce(&mut TurnTimings)) {
        if let Ok(mut timings) = self.timings.lock() {
            set(&mut timings);
        }
    }

    /// Numbers and fixed words only: never text, names, paths or IDs.
    fn log_timings(&self, resumed: bool, outcome: &'static str) {
        let Ok(t) = self.timings.lock().map(|t| *t) else {
            return;
        };
        let ms = |at: Instant| u64::try_from((at - t.received).as_millis()).unwrap_or(u64::MAX);
        tracing::info!(
            turn_seq = self.turn_seq,
            backend = self.backend.as_str(),
            resumed,
            outcome,
            started_ms = ms(t.started),
            checkpointed_ms = t.checkpointed.map(ms),
            backend_started_ms = t.backend_started.map(ms),
            first_event_ms = t.first_event.map(ms),
            first_text_ms = t.first_text.map(ms),
            complete_ms = ms(Instant::now()),
            "turn timing"
        );
    }
}

impl TurnScope {
    fn is_native(&self) -> bool {
        self.backend_name == BackendKind::Native.as_str()
    }

    /// Kind, paths, and shell command of a tool call by the agent of this turn. Only Zeal
    /// itself runs the MCP tools of the native agent.
    fn classify(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> (ToolActionKind, Vec<PathBuf>, Option<String>) {
        if self.is_native() {
            PermissionBroker::classify_native_tool(tool_name, input, &self.workspace_root)
        } else {
            PermissionBroker::classify_tool(tool_name, input, &self.workspace_root)
        }
    }

    fn hooks_for<'a>(
        &'a self,
        stage: HookStage,
        action: ToolActionKind,
        tool_name: &'a str,
    ) -> impl Iterator<Item = &'a Hook> {
        self.hooks
            .stage(stage)
            .filter(move |hook| hook.applies_to(tool_name, action.as_str()))
    }

    fn checkpoint(&self, kind: CheckpointKind, summary: String) -> CheckpointRequest {
        CheckpointRequest {
            session_id: self.session_id.clone(),
            workspace_root: self.workspace_root.to_string_lossy().into_owned(),
            turn_seq: self.turn_seq,
            kind,
            summary,
            protected_globs: self.protected_globs.clone(),
        }
    }
}

struct QueuedTurn {
    content: String,
    backend: Arc<dyn AgentBackend>,
    user_seq: u64,
    /// An autonomy change while this turn is queued cannot grant it more caller privileges.
    allow_privileged: bool,
    /// Set only for text that a person typed in an interactive client.
    resolve_mentions: bool,
    /// Optional active worktree directory to run the turn inside while keeping
    /// `session.workspace_root` at the primary checkout (e.g., `AddressReviewFindings`).
    work_dir_override: Option<PathBuf>,
    /// Cancelled when the user stops the session, also while this turn still waits.
    user_stop: CancellationToken,
    work_guard: WorkGuard,
    /// When the engine got the prompt.
    received_at: Instant,
}

/// Where the prompt of a turn comes from.
pub(super) enum TurnPrompt {
    New(String),
    /// Runs the prompt that is already stored at this sequence number again.
    Retry(u64),
}

type PidCallback = Arc<dyn Fn(u32) + Send + Sync>;

/// Calls the hook that is installed in `slot` at the time of the call.
fn forward_pid(slot: &Arc<std::sync::Mutex<Option<ChildPidCallback>>>) -> PidCallback {
    let slot = Arc::clone(slot);
    Arc::new(move |pid| {
        let hook = slot.lock().ok().and_then(|slot| slot.clone());
        if let Some(hook) = hook {
            hook(pid);
        }
    })
}

enum QueuedWork {
    Turn(QueuedTurn),
    Compact {
        backend: Arc<dyn AgentBackend>,
        bound_seq: u64,
        user_stop: CancellationToken,
        work_guard: WorkGuard,
    },
}

/// Held by queued and running work, and released just before the session reports `idle`.
struct WorkGuard {
    /// Keeps the workspace from being rewound.
    _workspace: Option<TurnGuard>,
    /// Keeps the worktree of the turn, if it has one of its own.
    _worktree: Option<WorktreeUse>,
    /// Keeps the workspace, which can be a worktree itself.
    _root: RootUse,
    /// Keeps the session from being handed to another backend. Dropped last, so whoever
    /// waits for the session finds everything above released.
    _busy: Arc<()>,
}

struct SessionTurnState {
    queue_tx: mpsc::UnboundedSender<QueuedWork>,
    active_cancel: Option<CancellationToken>,
    /// Given to all work of the session. Stopping cancels it and puts a new one here, so
    /// that later work is not affected.
    user_stop: CancellationToken,
    /// Cloned into every queued or running piece of work, so it is shared while there is any.
    busy: Arc<()>,
}

pub(crate) struct PendingPermission {
    pub(crate) session_id: String,
    pub(crate) tool_name: String,
    pub(crate) action: ToolActionKind,
    pub(crate) responder: oneshot::Sender<(PermissionDecision, Option<String>, &'static str)>,
}

impl SessionTurnState {
    /// Stops the running work and everything that waits behind it.
    fn stop(&mut self) {
        std::mem::take(&mut self.user_stop).cancel();
        if let Some(cancel) = &self.active_cancel {
            cancel.cancel();
        }
    }
}

/// The queue of a session, and what new work for it needs.
struct SessionQueue {
    queue_tx: mpsc::UnboundedSender<QueuedWork>,
    /// Held by a [`WorkGuard`].
    busy: Arc<()>,
    user_stop: CancellationToken,
}

impl SessionQueue {
    /// The number of pieces of work that run or wait. The state and `self` hold one each.
    fn work_ahead(&self) -> u32 {
        u32::try_from(Arc::strong_count(&self.busy).saturating_sub(2)).unwrap_or(u32::MAX)
    }
}

/// Tracks live in-memory session activity (executing turns and unresolved permission
/// requests) so `zeal-core` owns authoritative sidebar status and broadcasts compact
/// global `SessionActivityChanged` updates for both selected and unselected chats.
#[derive(Default)]
pub(crate) struct SessionActivityState {
    inner: std::sync::Mutex<SessionActivityInner>,
}

#[derive(Default)]
struct SessionActivityInner {
    running: HashSet<String>,
    approvals: HashMap<String, usize>,
    last_broadcast: HashMap<String, SessionActivity>,
}

impl SessionActivityState {
    fn lock(&self) -> std::sync::MutexGuard<'_, SessionActivityInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit_if_changed(
        inner: &mut SessionActivityInner,
        session_id: &str,
        activity: SessionActivity,
        tx: &broadcast::Sender<EventEnvelope>,
    ) {
        if inner.last_broadcast.get(session_id).copied() == Some(activity) {
            return;
        }
        inner
            .last_broadcast
            .insert(session_id.to_string(), activity);
        let _ = tx.send(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::SessionActivityChanged {
                session_id: session_id.to_string(),
                activity,
            },
        });
    }

    fn set_running(&self, session_id: &str, tx: &broadcast::Sender<EventEnvelope>) {
        let mut inner = self.lock();
        inner.running.insert(session_id.to_string());
        let activity = if inner.approvals.get(session_id).copied().unwrap_or(0) > 0 {
            SessionActivity::WaitingApproval
        } else {
            SessionActivity::Working
        };
        Self::emit_if_changed(&mut inner, session_id, activity, tx);
    }

    fn finish_running(
        &self,
        session_id: &str,
        fallback: SessionActivity,
        tx: &broadcast::Sender<EventEnvelope>,
    ) {
        let mut inner = self.lock();
        inner.running.remove(session_id);
        let activity = if inner.approvals.get(session_id).copied().unwrap_or(0) > 0 {
            SessionActivity::WaitingApproval
        } else {
            fallback
        };
        Self::emit_if_changed(&mut inner, session_id, activity, tx);
    }

    fn inc_approval(&self, session_id: &str, tx: &broadcast::Sender<EventEnvelope>) {
        let mut inner = self.lock();
        *inner.approvals.entry(session_id.to_string()).or_insert(0) += 1;
        Self::emit_if_changed(&mut inner, session_id, SessionActivity::WaitingApproval, tx);
    }

    fn dec_approval(
        &self,
        session_id: &str,
        fallback: Option<SessionActivity>,
        tx: &broadcast::Sender<EventEnvelope>,
    ) {
        let mut inner = self.lock();
        let remaining = match inner.approvals.get_mut(session_id) {
            Some(count) if *count > 1 => {
                *count -= 1;
                *count
            }
            Some(_) => {
                inner.approvals.remove(session_id);
                0
            }
            None => 0,
        };
        if remaining == 0 {
            let next = if inner.running.contains(session_id) {
                SessionActivity::Working
            } else {
                fallback.unwrap_or(SessionActivity::Idle)
            };
            Self::emit_if_changed(&mut inner, session_id, next, tx);
        }
    }

    fn overlay(&self, summaries: &mut [SessionSummary]) {
        let inner = self.lock();
        for summary in summaries {
            if inner
                .approvals
                .get(&summary.session_id)
                .copied()
                .unwrap_or(0)
                > 0
            {
                summary.activity = SessionActivity::WaitingApproval;
            } else if inner.running.contains(&summary.session_id) {
                summary.activity = SessionActivity::Working;
            }
        }
    }

    fn set_external(
        &self,
        session_id: &str,
        activity: SessionActivity,
        tx: &broadcast::Sender<EventEnvelope>,
    ) {
        let mut inner = self.lock();
        if inner.approvals.get(session_id).copied().unwrap_or(0) > 0
            || inner.running.contains(session_id)
        {
            return;
        }
        Self::emit_if_changed(&mut inner, session_id, activity, tx);
    }

    fn remove(&self, session_id: &str) {
        let mut inner = self.lock();
        inner.running.remove(session_id);
        inner.approvals.remove(session_id);
        inner.last_broadcast.remove(session_id);
    }
}

/// Ensures an executing turn or compaction clears its live `Working` status on every exit path.
struct RunningTurnGuard {
    activity: Arc<SessionActivityState>,
    tx: broadcast::Sender<EventEnvelope>,
    session_id: String,
    final_activity: Option<SessionActivity>,
}

impl RunningTurnGuard {
    fn enter(
        activity: &Arc<SessionActivityState>,
        tx: &broadcast::Sender<EventEnvelope>,
        session_id: &str,
    ) -> Self {
        activity.set_running(session_id, tx);
        Self {
            activity: Arc::clone(activity),
            tx: tx.clone(),
            session_id: session_id.to_string(),
            final_activity: None,
        }
    }
}

impl Drop for RunningTurnGuard {
    fn drop(&mut self) {
        let outcome = self.final_activity.unwrap_or(SessionActivity::Interrupted);
        self.activity
            .finish_running(&self.session_id, outcome, &self.tx);
    }
}

/// Ensures that if `evaluate_and_await_permission` is dropped early (e.g., by
/// `tokio::select!` on timeout or cancel in an adapter), the pending request is
/// evicted, audited, and resolved with `Deny` so the TUI never hangs.
struct PendingPermissionGuard {
    pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
    session_activity: Arc<SessionActivityState>,
    cleanup_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    store: Arc<EventStore>,
    write_lock: Arc<Mutex<()>>,
    tx: broadcast::Sender<EventEnvelope>,
    request_id: String,
    session_id: String,
    backend_name: String,
    tool_name: String,
    raw_args_json: String,
    rule_matched: String,
    completed: bool,
}

impl Drop for PendingPermissionGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        self.session_activity
            .dec_approval(&self.session_id, None, &self.tx);
        let pending_permissions = Arc::clone(&self.pending_permissions);
        let store = Arc::clone(&self.store);
        let write_lock = Arc::clone(&self.write_lock);
        let tx = self.tx.clone();
        let request_id = self.request_id.clone();
        let session_id = self.session_id.clone();
        let backend_name = self.backend_name.clone();
        let tool_name = self.tool_name.clone();
        let raw_args_json = self.raw_args_json.clone();
        let rule_matched = self.rule_matched.clone();

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                {
                    let mut map = pending_permissions.lock().await;
                    map.remove(&request_id);
                }
                record_audit(
                    &store,
                    PermissionAuditRecord {
                        id: Uuid::new_v4().to_string(),
                        session_id: session_id.clone(),
                        agent_id: None,
                        backend: backend_name,
                        tool_name,
                        args_json: raw_args_json,
                        decision: PermissionDecision::Deny,
                        rule_matched,
                        decided_by: "cancelled_or_timeout".to_string(),
                        created_at: now_unix_secs(),
                    },
                )
                .await;
                let _ = persist_and_broadcast(
                    &store,
                    &write_lock,
                    &tx,
                    &session_id,
                    ServerEvent::PermissionResolved {
                        request_id,
                        decision: PermissionDecision::Deny,
                        decided_by: "cancelled_or_timeout".to_string(),
                    },
                )
                .await;
            });
            if let Ok(mut tasks) = self.cleanup_tasks.lock() {
                tasks.push(task);
            }
        }
    }
}

/// Longest time [`CoreEngine::shutdown`] waits for turns and tasks to end.
const SHUTDOWN_WORK_TIMEOUT: Duration = Duration::from_secs(5);

/// Work that would be interrupted by stopping the engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineActivity {
    /// Sessions with a running or queued turn, and running side questions.
    pub turns: usize,
    /// Running or parked background tasks, and running subagents.
    pub tasks: usize,
    /// Open terminals.
    pub terminals: usize,
}

/// Core session command processor backed by [`EventStore`], [`PermissionBroker`],
/// [`BackendRegistry`], and live broadcast.
pub struct CoreEngine {
    store: Arc<EventStore>,
    /// Serializes SQLite writes + broadcast emission so broadcast consumers
    /// observe events in strictly monotonic `seq` order.
    write_lock: Arc<Mutex<()>>,
    /// Orders message persistence and compaction sequence bounds with queue insertion.
    enqueue_lock: Arc<Mutex<()>>,
    tx: broadcast::Sender<EventEnvelope>,
    config: LiveConfig,
    state_dir: PathBuf,
    checkpoints: Option<Arc<CheckpointService>>,
    hooks_dir: Option<PathBuf>,
    lsp: Option<Arc<LspManager>>,
    extensions: Option<Arc<Extensions>>,
    /// Directory with the user's own plugins and skills.
    config_dir: Option<PathBuf>,
    settings: Option<SettingsSource>,
    worktree_uses: Arc<WorktreeUses>,
    worktree_locations: Arc<WorktreeLocations>,
    checkout_states: Arc<Mutex<HashMap<String, WorktreeCreationState>>>,
    create_worktree_hook: Arc<std::sync::Mutex<Option<CreateWorktreeHook>>>,
    side_chats: SideChats,
    side_tasks: SideTasks,
    broker: Arc<PermissionBroker>,
    backends: Arc<BackendRegistry>,
    default_backend: BackendKind,
    child_pid_hook: Arc<std::sync::Mutex<Option<ChildPidCallback>>>,
    child_pid_exit_hook: Arc<std::sync::Mutex<Option<ChildPidCallback>>>,
    session_turns: Arc<Mutex<HashMap<String, SessionTurnState>>>,
    pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
    session_activity: Arc<SessionActivityState>,
    rate_limits: Arc<RateLimitTracker>,
    capabilities: Arc<CapabilityRegistry>,
    orchestrator: Arc<Orchestrator>,
    bridge: Arc<Mutex<Option<InternalMcpBridge>>>,
    /// The network part of every sandbox policy.
    sandbox_network: Arc<SandboxNetwork>,
    bridge_url: Arc<tokio::sync::OnceCell<String>>,
    bridge_cancel: CancellationToken,
    queue: Arc<TaskQueueScheduler>,
    terminal_tx: broadcast::Sender<EventEnvelope>,
    terminals: Arc<TerminalManager>,
    /// Cancels every turn, and keeps new ones from starting, when the engine ends.
    turns_stop: CancellationToken,
    updates: Option<Arc<Updates>>,
    browser: Option<Arc<BrowserService>>,
    sign_in: Option<Arc<SignInService>>,
    /// Live page events. Bounded and never stored.
    browser_tx: broadcast::Sender<EventEnvelope>,
    browser_turns: BrowserTurns,
    live_questions: LiveQuestions,
    github: Arc<GitHubAccountManager>,
    review_cache: Arc<ReviewCache>,
    feedback_previews: Arc<pull_requests::FeedbackPreviewStore>,
    pull_mutations: Arc<pull_requests::PullMutationStore>,
    next_caller_id: Arc<std::sync::atomic::AtomicU64>,
    caller_revocation_hooks: Arc<std::sync::Mutex<Vec<CallerRevokeHook>>>,
    clients: Arc<std::sync::Mutex<HashMap<CallerId, ClientSessions>>>,
}

/// The sessions one connected client has opened.
struct ClientSessions {
    kind: ClientKind,
    open: HashSet<String>,
}

/// Opaque identity assigned to one authenticated transport connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallerId(pub u64);

type CallerRevokeHook = Arc<dyn Fn(CallerId) + Send + Sync>;

/// RAII guard tying a transport connection's lifetime to caller-bound previews.
pub struct CallerGuard {
    caller_id: CallerId,
    hooks: Arc<std::sync::Mutex<Vec<CallerRevokeHook>>>,
}

impl CallerGuard {
    /// Returns the opaque [`CallerId`] owned by this connection.
    #[must_use]
    pub fn id(&self) -> CallerId {
        self.caller_id
    }
}

impl Drop for CallerGuard {
    fn drop(&mut self) {
        let hooks: Vec<CallerRevokeHook> = match self.hooks.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        for hook in hooks {
            hook(self.caller_id);
        }
    }
}

fn lock_clients(
    clients: &std::sync::Mutex<HashMap<CallerId, ClientSessions>>,
) -> std::sync::MutexGuard<'_, HashMap<CallerId, ClientSessions>> {
    clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl CoreEngine {
    /// Creates a new [`CoreEngine`] defaulting to [`EchoBackend`] for Phase 0
    /// compatibility and lightweight tests only.
    #[must_use]
    pub fn new(store: EventStore, config: impl Into<LiveConfig>) -> Self {
        let state_dir = std::env::temp_dir().join("zeal-default-state");
        Self::with_backends(
            store,
            config,
            state_dir,
            BackendRegistry::echo_only(),
            BackendKind::Echo,
        )
    }

    /// Creates a new [`CoreEngine`] with an explicit `state_dir`, [`BackendRegistry`],
    /// and default [`BackendKind`].
    #[must_use]
    pub fn with_backends(
        store: EventStore,
        config: impl Into<LiveConfig>,
        state_dir: PathBuf,
        backends: BackendRegistry,
        default_backend: BackendKind,
    ) -> Self {
        Self::with_shared_store(
            Arc::new(store),
            config,
            state_dir,
            backends,
            default_backend,
        )
    }

    /// Creates a new [`CoreEngine`] sharing an existing `Arc<EventStore>` (e.g.
    /// shared with [`NativeAgentBackend`] so SQLite is opened only once).
    #[must_use]
    pub fn with_shared_store(
        store: Arc<EventStore>,
        config: impl Into<LiveConfig>,
        state_dir: PathBuf,
        backends: BackendRegistry,
        default_backend: BackendKind,
    ) -> Self {
        let config = config.into();
        let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);
        let (terminal_tx, _terminal_rx) = broadcast::channel(TERMINAL_BROADCAST_CAPACITY);
        let terminals = Arc::new(TerminalManager::new(terminal_tx.clone()));
        let broker = Arc::new(PermissionBroker::with_live_config(
            config.clone(),
            state_dir.clone(),
        ));
        let rate_limits = Arc::new(RateLimitTracker::with_live_config(config.clone()));
        let backends = Arc::new(backends);
        let capabilities = Arc::new(CapabilityRegistry::new());
        let pending_permissions = Arc::new(Mutex::new(HashMap::new()));
        let session_activity = Arc::new(SessionActivityState::default());
        let write_lock = Arc::new(Mutex::new(()));
        let bridge_url = Arc::new(tokio::sync::OnceCell::new());
        let worktree_uses = Arc::new(WorktreeUses::default());
        let worktree_locations =
            Arc::new(WorktreeLocations::new(config.clone(), state_dir.clone()));
        let child_pid_hook = Arc::new(std::sync::Mutex::new(None));
        let child_pid_exit_hook = Arc::new(std::sync::Mutex::new(None));
        let sandbox_network = SandboxNetwork::new(state_dir.clone());
        let orchestrator = Arc::new(
            Orchestrator::new(
                Arc::clone(&store),
                Arc::clone(&backends),
                Arc::clone(&capabilities),
                state_dir.clone(),
                SandboxSettings::default(),
                None,
                tx.clone(),
            )
            .with_live_config(config.clone())
            .with_write_lock(Arc::clone(&write_lock))
            .with_worktree_uses(Arc::clone(&worktree_uses))
            .with_worktree_locations(Arc::clone(&worktree_locations))
            .with_sandbox_network(Arc::clone(&sandbox_network))
            .with_broker(Arc::clone(&broker))
            .with_pid_hooks(
                Arc::clone(&child_pid_hook),
                Arc::clone(&child_pid_exit_hook),
            ),
        );
        let live_questions = LiveQuestions::default();
        let queue = Arc::new(TaskQueueScheduler::new(
            QueueDeps {
                live_questions: live_questions.clone(),
                store: Arc::clone(&store),
                write_lock: Arc::clone(&write_lock),
                tx: tx.clone(),
                backends: Arc::clone(&backends),
                broker: Arc::clone(&broker),
                pending_permissions: Arc::clone(&pending_permissions),
                session_activity: Arc::clone(&session_activity),
                rate_limits: Arc::clone(&rate_limits),
                capabilities: Arc::clone(&capabilities),
                orchestrator: Arc::clone(&orchestrator),
                child_pid_hook: Arc::clone(&child_pid_hook),
                child_pid_exit_hook: Arc::clone(&child_pid_exit_hook),
                bridge_url: Arc::clone(&bridge_url),
                sandbox_network: Arc::clone(&sandbox_network),
                state_dir: state_dir.clone(),
                config: config.clone(),
                worktree_uses: Arc::clone(&worktree_uses),
                worktree_locations: Arc::clone(&worktree_locations),
                default_backend,
            },
            Arc::new(NoopNotifier),
        ));
        let review_cache = Arc::new(ReviewCache::new());
        let feedback_previews = Arc::new(pull_requests::FeedbackPreviewStore::new());
        let pull_mutations = Arc::new(pull_requests::PullMutationStore::new());
        let github = Arc::new(GitHubAccountManager::new(
            &state_dir,
            Arc::new(InMemorySecretStore::new()),
        ));
        {
            let cache = Arc::clone(&review_cache);
            let previews = Arc::clone(&feedback_previews);
            let mutations = Arc::clone(&pull_mutations);
            github.add_disconnect_hook(Arc::new(move |account_id| {
                cache.clear_account(account_id);
                previews.clear_account(account_id);
                mutations.clear_account(account_id);
            }));
        }
        let caller_revocation_hooks: Arc<std::sync::Mutex<Vec<CallerRevokeHook>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let clients: Arc<std::sync::Mutex<HashMap<CallerId, ClientSessions>>> = Arc::default();
        {
            let previews = Arc::clone(&feedback_previews);
            let mutations = Arc::clone(&pull_mutations);
            let clients = Arc::clone(&clients);
            let queue_for_hook = Arc::clone(&queue);
            let hook: CallerRevokeHook = Arc::new(move |caller_id| {
                previews.clear_caller(caller_id);
                mutations.clear_caller(caller_id);
                lock_clients(&clients).remove(&caller_id);
                queue_for_hook.clear_caller_focus(caller_id.0);
            });
            match caller_revocation_hooks.lock() {
                Ok(mut guard) => guard.push(hook),
                Err(poisoned) => poisoned.into_inner().push(hook),
            }
        }
        Self {
            store,
            write_lock,
            enqueue_lock: Arc::new(Mutex::new(())),
            tx,
            config,
            state_dir,
            worktree_locations,
            checkpoints: None,
            hooks_dir: None,
            lsp: None,
            extensions: None,
            config_dir: None,
            settings: None,
            worktree_uses,
            checkout_states: Arc::new(Mutex::new(HashMap::new())),
            create_worktree_hook: Arc::new(std::sync::Mutex::new(None)),
            side_chats: SideChats::default(),
            side_tasks: SideTasks::default(),
            broker,
            backends,
            default_backend,
            child_pid_hook,
            child_pid_exit_hook,
            session_turns: Arc::new(Mutex::new(HashMap::new())),
            pending_permissions,
            session_activity,
            rate_limits,
            capabilities,
            orchestrator,
            bridge: Arc::new(Mutex::new(None)),
            sandbox_network,
            bridge_url,
            bridge_cancel: CancellationToken::new(),
            queue,
            terminal_tx,
            terminals,
            turns_stop: CancellationToken::new(),
            updates: None,
            browser: None,
            sign_in: None,
            browser_tx: broadcast::channel(browser::EVENT_CAPACITY).0,
            browser_turns: BrowserTurns::default(),
            live_questions,
            github,
            review_cache,
            feedback_previews,
            pull_mutations,
            next_caller_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            caller_revocation_hooks,
            clients,
        }
    }

    /// Like [`Self::register_caller`], and keeps track of the sessions that this client opens.
    #[must_use]
    pub fn register_client(&self, kind: ClientKind) -> CallerGuard {
        let caller = self.register_caller();
        lock_clients(&self.clients).insert(
            caller.id(),
            ClientSessions {
                kind,
                open: HashSet::new(),
            },
        );
        caller
    }

    /// Notes that a client registered with [`Self::register_client`] opened `session_id`.
    pub fn note_session_open(&self, caller_id: CallerId, session_id: &str) {
        if let Some(client) = lock_clients(&self.clients).get_mut(&caller_id) {
            client.open.insert(session_id.to_string());
        }
    }

    /// The sessions other clients have open, if `caller_id` may get a blank chat back.
    /// Scripts and ACP editors expect every session they create to be a new one.
    fn blank_reuse_exclusions(&self, caller_id: CallerId) -> Option<Vec<String>> {
        let clients = lock_clients(&self.clients);
        if !matches!(
            clients.get(&caller_id)?.kind,
            ClientKind::Tui | ClientKind::Gui
        ) {
            return None;
        }
        Some(
            clients
                .iter()
                .filter(|(id, _)| **id != caller_id)
                .flat_map(|(_, client)| client.open.iter().cloned())
                .collect(),
        )
    }

    /// Registers one authenticated transport connection and returns a guard that
    /// revokes caller-bound previews when dropped.
    #[must_use]
    pub fn register_caller(&self) -> CallerGuard {
        let id = self
            .next_caller_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        CallerGuard {
            caller_id: CallerId(id),
            hooks: Arc::clone(&self.caller_revocation_hooks),
        }
    }

    /// Installs a hook invoked when a [`CallerGuard`] drops (disconnect cleanup).
    pub fn add_caller_revocation_hook(&self, hook: Arc<dyn Fn(CallerId) + Send + Sync>) {
        match self.caller_revocation_hooks.lock() {
            Ok(mut guard) => guard.push(hook),
            Err(poisoned) => poisoned.into_inner().push(hook),
        }
    }

    /// Enables the managed browser while `[browser]` has it enabled. `host_exe` is the
    /// program that starts it, the `zeal` binary itself.
    #[must_use]
    pub fn with_browser(self, host_exe: PathBuf) -> Self {
        let (on_spawn, on_exit) = self.process_callbacks();
        self.with_browser_launcher(Arc::new(ProcessLauncher {
            host_exe,
            callbacks: ProcessCallbacks { on_spawn, on_exit },
        }))
    }

    /// Like [`Self::with_browser`], with another way to start browsers.
    #[must_use]
    pub fn with_browser_launcher(mut self, launcher: Arc<dyn Launcher>) -> Self {
        self.browser = Some(Arc::new(BrowserService::new(
            self.state_dir.clone(),
            self.config.clone(),
            launcher,
            self.browser_tx.clone(),
            Arc::clone(&self.store),
        )));
        self
    }

    /// Live browser events: status, frames and console entries. They are never stored.
    #[must_use]
    pub fn subscribe_browser_events(&self) -> broadcast::Receiver<EventEnvelope> {
        if let Some(browser) = &self.browser {
            browser.start();
        }
        self.browser_tx.subscribe()
    }

    /// The latest browser status of `session_id`, for a client that missed events.
    #[must_use]
    pub fn browser_status(&self, session_id: &str) -> Option<EventEnvelope> {
        self.browser.as_ref()?.latest_status(session_id)
    }

    /// Enables `CheckForUpdate` and the daily check. The `zeal` binary always calls this.
    #[must_use]
    pub fn with_updates(mut self, checker: Arc<dyn UpdateCheck>) -> Self {
        self.updates = Some(Arc::new(Updates::new(checker, &self.state_dir)));
        self
    }

    /// Checks for new versions as long as `[updates] channel` asks for it. Returns only
    /// for an engine without update checks; the daemon runs this until it stops.
    pub async fn run_update_checks(&self) {
        if let Some(updates) = &self.updates {
            updates.run(&self.config, &self.tx).await;
        }
    }

    /// What a client that asked for the settings is also told: the newer version that the
    /// last check found. A client that connects after a check would not know of it
    /// until the next one.
    #[must_use]
    pub fn stored_update(&self) -> Option<EventEnvelope> {
        Some(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: self.updates.as_ref()?.newer()?,
        })
    }

    /// Counts the running work.
    pub async fn activity(&self) -> EngineActivity {
        let busy_sessions = self
            .session_turns
            .lock()
            .await
            .values()
            .filter(|state| Arc::strong_count(&state.busy) > 1)
            .count();
        let side_questions = self.side_chats.lock().map_or(0, |running| running.len());
        let setups = self
            .sign_in
            .as_ref()
            .map_or(0, |service| service.running_setups());
        EngineActivity {
            turns: busy_sessions + side_questions,
            tasks: self.queue.running_count().await + self.orchestrator.running_count() + setups,
            terminals: self.terminals.running_count(),
        }
    }

    /// Runs the hooks in `<config_dir>/hooks.toml` in every workspace.
    ///
    /// Hooks of trusted repositories always run; the `zeal` binary calls this to add
    /// the user's own.
    #[must_use]
    pub fn with_global_hooks(mut self, config_dir: PathBuf) -> Self {
        *self
            .broker
            .hooks_dir
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(config_dir.clone());
        self.hooks_dir = Some(config_dir);
        self
    }

    /// Enables checkpoints and rewind while `[checkpoints]` has them enabled.
    ///
    /// The `zeal` binary always calls this. Engines built without it take no
    /// snapshots, which keeps unrelated tests independent of git.
    #[must_use]
    pub fn with_safety_net(mut self) -> Self {
        self.checkpoints = Some(Arc::new(CheckpointService::new(
            self.config.clone(),
            self.state_dir.clone(),
        )));
        let temp_root = sandbox_temp_root(&self.state_dir);
        let cfg = self.config();
        let sandbox_cfg = &cfg.sandbox;
        let caps = if sandbox_cfg.app_container {
            zeal_sandbox::SandboxRunner::capabilities()
        } else {
            zeal_sandbox::SandboxRunner::capabilities_without_container()
        };
        tracing::info!(
            mode = ?sandbox_cfg.mode,
            process_tree_kill = caps.process_tree_kill,
            resource_quotas = caps.resource_quotas,
            fs_write_isolation = caps.fs_write_isolation,
            network_block = caps.network_block,
            network_allowlist = caps.network_allowlist,
            syscall_filter = caps.syscall_filter,
            app_container = sandbox_cfg.app_container && caps.app_container,
            default_fs_and_network_isolation =
                caps.fs_write_isolation || (sandbox_cfg.app_container && caps.app_container),
            "sandbox capabilities initialized"
        );
        SandboxNetwork::warm_up(sandbox_cfg);
        std::thread::spawn(move || {
            // Container profiles of runs that ended without removing them.
            #[cfg(windows)]
            zeal_sandbox::remove_stale_profiles();
            remove_old_sandbox_temp_dirs(&temp_root, SANDBOX_TEMP_MAX_AGE);
        });
        self
    }

    /// Enables language servers as configured by `[lsp]`. The `zeal` binary always calls this.
    #[must_use]
    pub fn with_code_intel(mut self) -> Self {
        let (on_spawn, on_exit) = self.process_callbacks();
        let hooks = ProcessHooks { on_spawn, on_exit };
        let idle_stop = lsp_idle_stop(&self.config());
        self.lsp = Some(Arc::new(LspManager::new(
            hooks,
            idle_stop,
            Arc::new(is_excluded),
        )));
        self
    }

    /// Enables the MCP servers and plugins in the user's configuration and in trusted
    /// repositories. The `zeal` binary always calls this. Engines built without it start no
    /// servers and resolve only local mentions.
    #[must_use]
    pub fn with_extensions(self, config_dir: PathBuf, secrets: Arc<dyn SecretStore>) -> Self {
        self.with_extension_limits(config_dir, secrets, Limits::default())
    }

    /// Like [`Self::with_extensions`], with other time limits.
    #[must_use]
    pub fn with_extension_limits(
        mut self,
        config_dir: PathBuf,
        secrets: Arc<dyn SecretStore>,
        limits: Limits,
    ) -> Self {
        let (on_spawn, on_exit) = self.process_callbacks();
        let config = self.config();
        let broker = Arc::clone(&self.broker);
        let hooks = ManagerHooks {
            on_spawn,
            on_exit,
            // The user approved a tool that may now do something else.
            tools_changed: Arc::new(move |server| {
                broker.revoke_tool_grants(&format!("mcp__{server}__"));
            }),
        };
        let extensions = Extensions::new(
            &config,
            Arc::new(load_plugins(&config, &config_dir)),
            &self.state_dir,
            Arc::clone(&secrets),
            hooks,
            limits,
        )
        .with_sandbox_network(Arc::clone(&self.sandbox_network));
        self.extensions = Some(Arc::new(extensions));
        self.github = Arc::new(GitHubAccountManager::new(
            &self.state_dir,
            Arc::clone(&secrets),
        ));
        {
            let cache = Arc::clone(&self.review_cache);
            let previews = Arc::clone(&self.feedback_previews);
            let mutations = Arc::clone(&self.pull_mutations);
            self.github.add_disconnect_hook(Arc::new(move |account_id| {
                cache.clear_account(account_id);
                previews.clear_account(account_id);
                mutations.clear_account(account_id);
            }));
        }
        self.settings = Some(SettingsSource::new(config_dir.clone(), secrets, config));
        self.worktree_locations.set_config_dir(config_dir.clone());
        self.config_dir = Some(config_dir);
        self
    }

    /// Replaces the outbound GitHub REST transport (used by offline tests).
    #[must_use]
    pub fn with_github_transport(self, transport: Arc<dyn GitHubTransport>) -> Self {
        self.github.set_transport(transport);
        self
    }

    /// Replaces the outbound GitHub REST transport in place (used by offline tests).
    pub fn set_github_transport(&self, transport: Arc<dyn GitHubTransport>) {
        self.github.set_transport(transport);
    }

    /// Returns the engine's credential-isolated GitHub account manager.
    #[must_use]
    pub fn github(&self) -> &Arc<GitHubAccountManager> {
        &self.github
    }

    /// Returns whether a revision-scoped review page is currently held in memory.
    #[must_use]
    pub fn has_cached_review_page(
        &self,
        session_id: &str,
        account_id: &str,
        pull: &zeal_protocol::PullKey,
        head_sha: &str,
        section: zeal_protocol::ReviewSection,
        page: u32,
    ) -> bool {
        self.review_cache
            .has_page(session_id, account_id, pull, head_sha, section, page)
    }

    /// Callbacks for long-lived child processes. They use the hooks installed at the time
    /// of the call.
    fn process_callbacks(&self) -> (PidCallback, PidCallback) {
        (
            forward_pid(&self.child_pid_hook),
            forward_pid(&self.child_pid_exit_hook),
        )
    }

    /// Installs a custom desktop notification sink for background task queue events.
    #[must_use]
    pub fn with_notifier(self, notifier: Arc<dyn Notifier>) -> Self {
        self.queue.set_notifier(notifier);
        self
    }

    /// Overrides the clock used for pull request cache TTL and rate-limit throttling.
    pub fn set_pull_lookup_clock(&self, clock: crate::extensions::PullLookupClock) {
        if let Some(extensions) = &self.extensions {
            extensions.set_pull_lookup_clock(clock);
        }
    }

    /// Recover interrupted tasks/subagents and dispatch persisted work once the daemon owns IPC.
    pub async fn start_task_queue(&self) {
        self.reconcile_interrupted_sessions().await;
        self.orchestrator.recover_interrupted().await;
        self.queue.start().await;
    }

    /// Check persistent work before checking running slots so a claim cannot slip between them.
    pub async fn has_queued_tasks(&self) -> Result<bool, CoreError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store.has_queued_tasks())
            .await
            .map_err(|err| CoreError::Internal(format!("check queued tasks failed: {err}")))?
    }

    /// Lists all tasks in the persistent background task queue.
    pub async fn list_tasks(&self) -> Result<Vec<zeal_protocol::TaskSummary>, CoreError> {
        self.queue.list().await
    }

    /// Cancels turns, side questions, background tasks, terminals, the Internal MCP Bridge,
    /// and all MCP servers. Call this before the process ends.
    pub async fn shutdown(&self) {
        self.turns_stop.cancel();
        let waiting: Vec<PendingPermission> = self
            .pending_permissions
            .lock()
            .await
            .drain()
            .map(|(_, pending)| pending)
            .collect();
        for pending in waiting {
            let _ = pending.responder.send((
                PermissionDecision::Deny,
                Some("Zeal is stopping".to_string()),
                "cancelled",
            ));
        }
        // Closing a terminal can block.
        let terminals = Arc::clone(&self.terminals);
        let closing = tokio::task::spawn_blocking(move || terminals.close_all());
        self.orchestrator.cancel_all();
        if let Some(browser) = &self.browser {
            browser.shutdown().await;
        }
        if let Some(sign_in) = &self.sign_in {
            sign_in.shutdown().await;
        }
        self.queue.shutdown().await;
        self.bridge_cancel.cancel();
        if let Some(bridge) = self.bridge.lock().await.take() {
            bridge.shutdown();
        }
        self.end_side_questions().await;
        if let Some(extensions) = &self.extensions {
            extensions.shutdown().await;
        }
        if let Err(err) = closing.await {
            warn!(error = %err, "failed to close the terminals");
        }
        // A cancelled turn ends its child processes before it reports that it is done.
        let ended = tokio::time::timeout(SHUTDOWN_WORK_TIMEOUT, async {
            loop {
                let activity = self.activity().await;
                if activity.turns == 0 && activity.tasks == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if ended.is_err() {
            warn!("some work did not end in time");
        }
    }

    /// Installs a callback invoked immediately whenever a backend spawns a child
    /// subprocess (used by `zeal-daemon` to register child PIDs for D18 checks).
    pub fn set_child_pid_hook(&self, hook: ChildPidCallback) {
        if let Ok(mut slot) = self.child_pid_hook.lock() {
            *slot = Some(hook);
        }
    }

    /// Installs a callback invoked after a backend turn exits so spawned child
    /// PIDs can be unregistered from `ChildPidRegistry` (avoiding PID-reuse lockouts).
    pub fn set_child_pid_exit_hook(&self, hook: ChildPidCallback) {
        if let Ok(mut slot) = self.child_pid_exit_hook.lock() {
            *slot = Some(hook);
        }
    }

    /// Returns the active [`ZealConfig`].
    #[must_use]
    pub fn config(&self) -> Arc<ZealConfig> {
        self.config.current()
    }

    /// Returns the shared [`RateLimitTracker`] (used by background routing and Phase 3C queues).
    #[must_use]
    pub fn rate_limits(&self) -> Arc<RateLimitTracker> {
        Arc::clone(&self.rate_limits)
    }

    /// Subscribes to live [`EventEnvelope`]s emitted after SQLite persistence.
    #[must_use]
    pub fn subscribe_broadcast(&self) -> broadcast::Receiver<EventEnvelope> {
        self.tx.subscribe()
    }

    /// Subscribes to live ephemeral terminal events (`TerminalOutput` / `TerminalExited`).
    ///
    /// Kept on a separate bounded channel so heavy terminal output never evicts
    /// persisted session events from [`Self::subscribe_broadcast`].
    #[must_use]
    pub fn subscribe_terminal_events(&self) -> broadcast::Receiver<EventEnvelope> {
        self.terminal_tx.subscribe()
    }

    /// Terminal events for a client that missed some of [`Self::subscribe_terminal_events`].
    #[must_use]
    pub fn catch_up_terminals(&self, follower: &TerminalFollower) -> Vec<EventEnvelope> {
        follower.catch_up(|session_id| self.terminals.snapshot(session_id))
    }

    /// Registers an optional hook invoked when `CreateWorktree` starts (used in tests).
    #[doc(hidden)]
    pub fn set_create_worktree_hook(&self, hook: CreateWorktreeHook) {
        if let Ok(mut slot) = self.create_worktree_hook.lock() {
            *slot = Some(hook);
        }
    }

    /// Queries persisted events for `session_id` with `seq > last_seen_seq`.
    pub async fn events_since(
        &self,
        session_id: &str,
        last_seen_seq: u64,
    ) -> Result<Vec<EventEnvelope>, CoreError> {
        let store = Arc::clone(&self.store);
        let session_id = session_id.to_string();
        let mut events =
            tokio::task::spawn_blocking(move || store.events_since(&session_id, last_seen_seq))
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;
        self.live_questions.restore(&mut events);
        Ok(events)
    }

    /// Lists all persisted sessions.
    pub async fn list_sessions(&self) -> Result<Vec<SessionRecord>, CoreError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store.list_sessions())
            .await
            .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))?
    }

    /// Lists redacted permission audit records for `session_id`.
    pub async fn list_permission_audit(
        &self,
        session_id: &str,
    ) -> Result<Vec<PermissionAuditRecord>, CoreError> {
        let store = Arc::clone(&self.store);
        let sid = session_id.to_string();
        tokio::task::spawn_blocking(move || store.list_permission_audit(&sid))
            .await
            .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))?
    }

    /// Resolves an ACP agent configuration respecting Workspace Trust (D19).
    ///
    /// Precedence: global user `[acp.agents.*]` -> built-in presets (`agy`,
    /// `gemini`, `opencode`) -> project `.zeal/config.toml` `[acp.agents.*]`
    /// (ONLY when `trust.state == WorkspaceTrustState::Trusted`).
    /// A project config can never override or hijack a global or built-in preset.
    pub fn resolve_acp_agent(
        &self,
        agent_name: &str,
        trust: &WorkspaceTrust,
    ) -> Result<AcpAgentConfig, String> {
        resolve_acp_agent_config(&self.config().acp, agent_name, trust)
    }

    /// Keeps the worktree that holds `root`, if any, for as long as the result lives.
    async fn use_root(&self, root: &str) -> Result<Result<RootUse, String>, CoreError> {
        let uses = Arc::clone(&self.worktree_uses);
        let root = PathBuf::from(root);
        blocking(move || Ok(uses.acquire_root(&root))).await
    }

    /// Resolves the active isolated worktree execution directory for `session`, if any.
    ///
    /// Fails closed when an active worktree record exists whose directory is missing
    /// or currently being removed, rather than silently falling back to the primary checkout.
    pub(super) async fn resolve_session_worktree(
        &self,
        session: &SessionRecord,
    ) -> Result<Option<(PathBuf, WorktreeUse)>, String> {
        let store = Arc::clone(&self.store);
        let uses = Arc::clone(&self.worktree_uses);
        let git_bin = self.config().checkpoints.git_binary.clone();
        let session_id = session.id.clone();
        let session_root = PathBuf::from(&session.workspace_root);
        blocking(move || {
            let worktrees = store.list_worktrees(&session_id)?;
            let Some(rec) = worktrees
                .into_iter()
                .find(|w| w.status == WorktreeStatus::Active)
            else {
                return Ok(Ok(None));
            };
            // Acquire the usage guard before checking the directory so concurrent
            // cleanup cannot remove the worktree between check and execution.
            let Some(wt_use) = uses.acquire(&rec.id) else {
                return Ok(Err(
                    "active worktree is being removed; refusing to fall back to the original checkout"
                        .to_string(),
                ));
            };
            let wt_path = PathBuf::from(&rec.path);
            if !wt_path.is_dir() {
                return Ok(Err(
                    "active worktree directory no longer exists; refusing to fall back to the original checkout"
                        .to_string(),
                ));
            }
            if let Err(reason) = verify_worktree_path(&wt_path, &session_root) {
                return Ok(Err(reason));
            }
            let effective_dir = find_git(git_bin.as_deref(), &session_root)
                .and_then(|git| WorktreeManager::new(git, session_root.clone()))
                .map_or_else(
                    |_| wt_path.clone(),
                    |mgr| resolve_worktree_execution_dir(&session_root, mgr.repo_root(), &wt_path),
                );
            Ok(Ok(Some((effective_dir, wt_use))))
        })
        .await
        .map_err(|err| err.to_string())?
    }

    pub(super) async fn is_session_busy(&self, session_id: &str) -> bool {
        self.session_turns
            .lock()
            .await
            .get(session_id)
            .is_some_and(|state| Arc::strong_count(&state.busy) > 1)
    }

    pub(super) async fn enqueue_user_turn(
        &self,
        session_id: String,
        prompt: TurnPrompt,
        resolve_mentions: bool,
        allow_privileged: bool,
        worktree: Option<(PathBuf, WorktreeUse)>,
    ) -> Result<CommandOutcome, CoreError> {
        self.enqueue_user_turn_checked(
            session_id,
            prompt,
            resolve_mentions,
            allow_privileged,
            worktree,
            false,
        )
        .await
    }

    pub(super) async fn enqueue_user_turn_checked(
        &self,
        session_id: String,
        prompt: TurnPrompt,
        mut resolve_mentions: bool,
        allow_privileged: bool,
        worktree: Option<(PathBuf, WorktreeUse)>,
        reject_if_busy: bool,
    ) -> Result<CommandOutcome, CoreError> {
        let received_at = Instant::now();
        let store = Arc::clone(&self.store);
        let sid_check = session_id.clone();
        let session = tokio::task::spawn_blocking(move || store.get_session(&sid_check))
            .await
            .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;

        let backend: Arc<dyn AgentBackend> = if session.active_backend == BackendKind::Acp {
            let store_t = Arc::clone(&self.store);
            let root_t = session.workspace_root.clone();
            let trust = blocking(move || Ok(WorkspaceTrust::evaluate(&store_t, &root_t))).await?;
            let config = self.config();
            let agent_name = session
                .acp_agent
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(config.acp.default_agent.as_str());
            match self.resolve_acp_agent(agent_name, &trust) {
                Ok(cfg) => Arc::new(AcpBackend::new(cfg)),
                Err(reason) => {
                    return Ok(CommandOutcome::Rejected { reason });
                }
            }
        } else {
            let Some(backend) = self.backends.get(session.active_backend) else {
                return Ok(CommandOutcome::Rejected {
                    reason: format!(
                        "backend '{}' is not registered",
                        session.active_backend.as_str()
                    ),
                });
            };
            backend
        };
        let backend = match self
            .backend_for_account(backend, session.account.clone(), &session.workspace_root)
            .await?
        {
            Ok(backend) => backend,
            Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
        };

        let root_use = match self.use_root(&session.workspace_root).await? {
            Ok(root_use) => root_use,
            Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
        };
        let workspace_guard = match &self.checkpoints {
            Some(service) => {
                let service = Arc::clone(service);
                let root = session.workspace_root.clone();
                let guard = blocking(move || Ok(service.try_begin_turn(&root))).await?;
                if guard.is_none() {
                    return Ok(CommandOutcome::Rejected {
                        reason: "this workspace is being rewound; try again".to_string(),
                    });
                }
                guard
            }
            None => None,
        };

        // Ensure the loopback Internal MCP Bridge is running before turns that
        // can delegate to external CLIs (D18).
        if matches!(
            session.active_backend,
            BackendKind::Claude | BackendKind::Codex | BackendKind::Acp | BackendKind::Native
        ) {
            let _ = self.ensure_bridge().await;
        }

        // Hold enqueue_lock only while persisting the message and pushing onto the queue.
        let _enqueue_guard = self.enqueue_lock.lock().await;
        if reject_if_busy && self.is_session_busy(&session_id).await {
            return Ok(CommandOutcome::Rejected {
                reason:
                    "Session is busy with an active turn. Wait for it to finish and retry sending."
                        .to_string(),
            });
        }
        // The backend was chosen before the lock was taken.
        let store = Arc::clone(&self.store);
        let sid = session_id.clone();
        let current = blocking(move || store.get_session(&sid)).await?;
        if current.active_backend != session.active_backend
            || current.acp_agent != session.acp_agent
            || current.account != session.account
        {
            return Ok(CommandOutcome::Rejected {
                reason: "the session was switched to another agent; send the message again"
                    .to_string(),
            });
        }
        // A chat that already talks to a provider keeps it.
        if let Some(off) = self.config().off_provider(
            current.active_backend,
            current.model.as_deref(),
            current.acp_agent.as_deref(),
        ) && !self.chat_keeps(&current, &off).await?
        {
            return Ok(CommandOutcome::Rejected {
                reason: off.off_reason(),
            });
        }
        let queue = self.ensure_session_worker(&session_id).await;
        let work_ahead = queue.work_ahead();
        let (content, user_seq) = match prompt {
            TurnPrompt::New(content) => {
                let user_event = persist_and_broadcast(
                    &self.store,
                    &self.write_lock,
                    &self.tx,
                    &session_id,
                    ServerEvent::UserMessage {
                        content: content.clone(),
                    },
                )
                .await?;
                let store = Arc::clone(&self.store);
                let sid = session_id.clone();
                let title_source = content.clone();
                let updated_summaries = blocking(move || {
                    if store
                        .maybe_auto_title_session(&sid, &title_source)?
                        .is_some()
                    {
                        Ok(Some(store.list_session_summaries()?))
                    } else {
                        Ok(None)
                    }
                })
                .await;
                match updated_summaries {
                    Ok(Some(mut sessions)) => {
                        self.session_activity.overlay(&mut sessions);
                        let _ = self.tx.send(EventEnvelope {
                            session_id: String::new(),
                            seq: 0,
                            event: ServerEvent::SessionList { sessions },
                        });
                    }
                    Ok(None) => {}
                    // The message is already stored, so its turn must still run.
                    Err(err) => warn!(error = %err, "could not title the session"),
                }
                (content, user_event.seq)
            }
            TurnPrompt::Retry(turn_seq) => {
                if work_ahead > 0 {
                    return Ok(CommandOutcome::Rejected {
                        reason: "a turn is already running; wait for it or stop it first"
                            .to_string(),
                    });
                }
                let store = Arc::clone(&self.store);
                let sid = session_id.clone();
                let events = blocking(move || store.events_since(&sid, 0)).await?;
                match retryable_prompt(&events, turn_seq) {
                    Ok(content) => {
                        // Written by others, so its mentions stay plain text.
                        resolve_mentions &= !pull_requests::is_quoted_feedback(&content);
                        (content, turn_seq)
                    }
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                }
            }
        };
        if work_ahead > 0 {
            // Stored before the turn can start, so clients see it wait first.
            persist_and_broadcast(
                &self.store,
                &self.write_lock,
                &self.tx,
                &session_id,
                ServerEvent::TurnQueued {
                    user_seq,
                    position: work_ahead,
                },
            )
            .await?;
        }

        let SessionQueue {
            queue_tx,
            busy,
            user_stop,
        } = queue;
        let (work_dir_override, worktree_use) = worktree.unzip();
        let work_guard = WorkGuard {
            _workspace: workspace_guard,
            _busy: busy,
            _worktree: worktree_use,
            _root: root_use,
        };
        queue_tx
            .send(QueuedWork::Turn(QueuedTurn {
                content,
                backend,
                user_seq,
                resolve_mentions,
                allow_privileged,
                work_dir_override,
                user_stop,
                work_guard,
                received_at,
            }))
            .map_err(|_| {
                CoreError::Internal("session turn worker closed unexpectedly".to_string())
            })?;
        drop(_enqueue_guard);

        Ok(CommandOutcome::Accepted {
            session_id: Some(session_id),
        })
    }

    /// Handles a [`ClientCommand`], enforcing `allow_privileged` for privileged
    /// commands, persisting resulting events to SQLite, and broadcasting them
    /// after commit.
    pub async fn handle_command(
        &self,
        cmd: ClientCommand,
        allow_privileged: bool,
    ) -> Result<CommandOutcome, CoreError> {
        self.handle_command_from_caller(cmd, allow_privileged, CallerId(0))
            .await
    }

    /// Handles a [`ClientCommand`] on behalf of an authenticated transport caller.
    pub async fn handle_command_from_caller(
        &self,
        cmd: ClientCommand,
        allow_privileged: bool,
        caller_id: CallerId,
    ) -> Result<CommandOutcome, CoreError> {
        if cmd.is_privileged() && !allow_privileged {
            return Ok(CommandOutcome::Rejected {
                reason: "privileged command rejected for unprivileged caller".to_string(),
            });
        }

        let resolve_mentions = matches!(cmd, ClientCommand::SendPrompt { .. });
        match cmd {
            ClientCommand::CreateSession {
                workspace_root,
                title,
                backend,
                model,
                autonomy_mode,
                acp_agent,
                reasoning_effort,
                account,
            } => {
                let resolved_backend = backend.unwrap_or_else(|| {
                    self.config()
                        .routing
                        .default_backend
                        .unwrap_or(self.default_backend)
                });
                let resolved_mode = cap_autonomy_for_caller(
                    autonomy_mode.unwrap_or(self.config().permissions.default_mode),
                    allow_privileged,
                );
                let acp_agent = self.named_agent(resolved_backend, acp_agent);
                if let Some(dir) = account.as_deref()
                    && let Some(reason) = self
                        .refuse_account(resolved_backend, dir, &workspace_root)
                        .await?
                {
                    return Ok(CommandOutcome::Rejected { reason });
                }
                let _guard = self.write_lock.lock().await;
                let store = Arc::clone(&self.store);
                let open_elsewhere = self
                    .blank_reuse_exclusions(caller_id)
                    .filter(|_| allow_privileged);
                let (session_id, envelope) = tokio::task::spawn_blocking(move || {
                    let (session, reused) = store.create_or_reuse_blank_session(
                        &workspace_root,
                        title.as_deref(),
                        resolved_backend,
                        zeal_protocol::explicit_model(model.as_deref()),
                        acp_agent.as_deref(),
                        reasoning_effort.as_deref(),
                        resolved_mode,
                        open_elsewhere.as_deref(),
                        account.as_deref(),
                    )?;
                    if reused {
                        return Ok::<_, CoreError>((session.id, None));
                    }
                    let env = store.append_event(
                        &session.id,
                        None,
                        &ServerEvent::SessionCreated {
                            session_id: session.id.clone(),
                            title: session.title,
                        },
                    )?;
                    Ok::<_, CoreError>((session.id, Some(env)))
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;

                self.note_session_open(caller_id, &session_id);

                if let Some(envelope) = envelope {
                    let _ = self.tx.send(envelope);
                }
                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::ListSessions => {
                let store = Arc::clone(&self.store);
                let mut summaries =
                    tokio::task::spawn_blocking(move || store.list_session_summaries())
                        .await
                        .map_err(|err| {
                            CoreError::Internal(format!("blocking task failed: {err}"))
                        })??;
                self.session_activity.overlay(&mut summaries);
                Ok(CommandOutcome::Sessions(summaries))
            }

            ClientCommand::RenameSession { session_id, title } => {
                let store = Arc::clone(&self.store);
                let mut summaries = tokio::task::spawn_blocking(move || {
                    store.rename_session(&session_id, &title)?;
                    store.list_session_summaries()
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;
                self.session_activity.overlay(&mut summaries);
                let _ = self.tx.send(EventEnvelope {
                    session_id: String::new(),
                    seq: 0,
                    event: ServerEvent::SessionList {
                        sessions: summaries.clone(),
                    },
                });
                Ok(CommandOutcome::Sessions(summaries))
            }

            ClientCommand::PinSession { session_id, pinned } => {
                let store = Arc::clone(&self.store);
                let mut summaries = tokio::task::spawn_blocking(move || {
                    store.pin_session(&session_id, pinned)?;
                    store.list_session_summaries()
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;
                self.session_activity.overlay(&mut summaries);
                let _ = self.tx.send(EventEnvelope {
                    session_id: String::new(),
                    seq: 0,
                    event: ServerEvent::SessionList {
                        sessions: summaries.clone(),
                    },
                });
                Ok(CommandOutcome::Sessions(summaries))
            }

            ClientCommand::ArchiveSession {
                session_id,
                archived,
            } => {
                let store = Arc::clone(&self.store);
                let mut summaries = tokio::task::spawn_blocking(move || {
                    store.archive_session(&session_id, archived)?;
                    store.list_session_summaries()
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;
                self.session_activity.overlay(&mut summaries);
                let _ = self.tx.send(EventEnvelope {
                    session_id: String::new(),
                    seq: 0,
                    event: ServerEvent::SessionList {
                        sessions: summaries.clone(),
                    },
                });
                Ok(CommandOutcome::Sessions(summaries))
            }

            ClientCommand::MoveSessionWorkspace {
                session_id,
                workspace_root,
            } => {
                self.checkout_states.lock().await.remove(&session_id);
                let store = Arc::clone(&self.store);
                let sid_moved = session_id.clone();
                let (mut summaries, links) = tokio::task::spawn_blocking(move || {
                    store.move_session_workspace(&session_id, &workspace_root)?;
                    let links = store.list_session_pull_links(&session_id)?;
                    let summaries = store.list_session_summaries()?;
                    Ok::<_, CoreError>((summaries, links))
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;
                self.session_activity.overlay(&mut summaries);
                let _ = self.tx.send(EventEnvelope {
                    session_id: String::new(),
                    seq: 0,
                    event: ServerEvent::SessionList {
                        sessions: summaries.clone(),
                    },
                });
                pull_requests::broadcast_pulls_updated(self, sid_moved, links, false);
                Ok(CommandOutcome::Sessions(summaries))
            }

            ClientCommand::DeleteSession { session_id } => self.delete_session(session_id).await,

            ClientCommand::SubscribeSession {
                session_id,
                last_seen_seq,
            } => {
                let events = self.events_since(&session_id, last_seen_seq).await?;
                Ok(CommandOutcome::Replay { session_id, events })
            }

            ClientCommand::ResyncSession { session_id } => {
                let events = self.events_since(&session_id, 0).await?;
                Ok(CommandOutcome::Replay { session_id, events })
            }

            ClientCommand::SendMessage {
                session_id,
                content,
            }
            | ClientCommand::SendPrompt {
                session_id,
                content,
            } => {
                let store = Arc::clone(&self.store);
                let sid_lookup = session_id.clone();
                let session = blocking(move || store.get_session(&sid_lookup)).await?;
                let worktree = match self.resolve_session_worktree(&session).await {
                    Ok(wt) => wt,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                self.enqueue_user_turn(
                    session_id,
                    TurnPrompt::New(content),
                    resolve_mentions,
                    allow_privileged,
                    worktree,
                )
                .await
            }

            ClientCommand::RetryTurn {
                session_id,
                turn_seq,
            } => {
                let store = Arc::clone(&self.store);
                let sid_lookup = session_id.clone();
                let session = blocking(move || store.get_session(&sid_lookup)).await?;
                let worktree = match self.resolve_session_worktree(&session).await {
                    Ok(wt) => wt,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                // The user asked for this prompt, so its mentions count as typed.
                self.enqueue_user_turn(
                    session_id,
                    TurnPrompt::Retry(turn_seq),
                    true,
                    allow_privileged,
                    worktree,
                )
                .await
            }

            ClientCommand::CancelTurn { session_id } => {
                if let Some(state) = self.session_turns.lock().await.get_mut(&session_id) {
                    state.stop();
                }
                // Propagate parent cancel to all active delegated child subagents and
                // revoke their Internal MCP Bridge tokens immediately (D18).
                self.orchestrator.cancel_children(&session_id);
                // If this session belongs to a queued/parked background task, cancel
                // the task cleanly so it does not stay stuck Parked.
                self.queue.cancel_by_session(&session_id).await;

                let pending_for_session: Vec<PendingPermission> = {
                    let mut map = self.pending_permissions.lock().await;
                    let keys: Vec<String> = map
                        .iter()
                        .filter(|(_, p)| p.session_id == session_id)
                        .map(|(k, _)| k.clone())
                        .collect();
                    keys.into_iter().filter_map(|k| map.remove(&k)).collect()
                };
                for entry in pending_for_session {
                    let _ = entry.responder.send((
                        PermissionDecision::Deny,
                        Some("turn cancelled".to_string()),
                        "cancelled",
                    ));
                }

                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::ApprovePermission { request_id, scope } => {
                let entry = {
                    let mut map = self.pending_permissions.lock().await;
                    map.remove(&request_id)
                };
                let Some(pending) = entry else {
                    return Ok(CommandOutcome::Rejected {
                        reason: format!(
                            "unknown or already resolved permission request '{request_id}'"
                        ),
                    });
                };

                if pending.responder.is_closed() {
                    return Ok(CommandOutcome::Rejected {
                        reason: format!("permission request '{request_id}' is no longer active"),
                    });
                }

                let decision = match scope {
                    PermissionScope::Once => PermissionDecision::AllowOnce,
                    PermissionScope::Session => {
                        self.broker.grant_session_allow(
                            &pending.session_id,
                            &pending.tool_name,
                            pending.action,
                        );
                        PermissionDecision::AllowSession
                    }
                };
                let sid = pending.session_id.clone();
                let _ = pending.responder.send((decision, None, "user"));
                Ok(CommandOutcome::Accepted {
                    session_id: Some(sid),
                })
            }

            ClientCommand::DenyPermission { request_id, reason } => {
                let entry = {
                    let mut map = self.pending_permissions.lock().await;
                    map.remove(&request_id)
                };
                let Some(pending) = entry else {
                    return Ok(CommandOutcome::Rejected {
                        reason: format!(
                            "unknown or already resolved permission request '{request_id}'"
                        ),
                    });
                };

                let sid = pending.session_id.clone();
                let _ = pending
                    .responder
                    .send((PermissionDecision::Deny, reason, "user"));
                Ok(CommandOutcome::Accepted {
                    session_id: Some(sid),
                })
            }

            ClientCommand::SetAutonomyMode { session_id, mode } => {
                let _guard = self.write_lock.lock().await;
                let store = Arc::clone(&self.store);
                let sid = session_id.clone();
                let envelope = tokio::task::spawn_blocking(move || {
                    let updated = store.update_autonomy_mode(&sid, mode)?;
                    store.append_event(
                        &sid,
                        None,
                        &ServerEvent::SessionUpdated {
                            session_id: sid.clone(),
                            autonomy_mode: updated.autonomy_mode,
                            active_backend: updated.active_backend,
                            model: updated.model,
                            acp_agent: updated.acp_agent,
                            reasoning_effort: updated.reasoning_effort,
                            account: updated.account,
                        },
                    )
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;

                let _ = self.tx.send(envelope);
                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::SetSessionBackend {
                session_id,
                backend,
                model,
                acp_agent,
                reasoning_effort,
            } => {
                let _enqueue_guard = self.enqueue_lock.lock().await;
                let busy = self
                    .session_turns
                    .lock()
                    .await
                    .get(&session_id)
                    .is_some_and(|state| Arc::strong_count(&state.busy) > 1);
                if busy {
                    return Ok(CommandOutcome::Rejected {
                        reason: "cannot change model or reasoning while a turn is active; cancel the turn first".to_string(),
                    });
                }
                if let Some(reason) = self
                    .refuse_switch(&session_id, backend, model.as_deref(), acp_agent.as_deref())
                    .await?
                {
                    return Ok(CommandOutcome::Rejected { reason });
                }
                let acp_agent = self.named_agent(backend, acp_agent);
                let _guard = self.write_lock.lock().await;
                let store = Arc::clone(&self.store);
                let sid = session_id.clone();
                let envelope = tokio::task::spawn_blocking(move || {
                    let updated = store.update_session_backend_full(
                        &sid,
                        backend,
                        zeal_protocol::explicit_model(model.as_deref()),
                        acp_agent.as_deref(),
                        reasoning_effort.as_deref(),
                    )?;
                    store.append_event(
                        &sid,
                        None,
                        &ServerEvent::SessionUpdated {
                            session_id: sid.clone(),
                            autonomy_mode: updated.autonomy_mode,
                            active_backend: updated.active_backend,
                            model: updated.model,
                            acp_agent: updated.acp_agent,
                            reasoning_effort: updated.reasoning_effort,
                            account: updated.account,
                        },
                    )
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;

                let _ = self.tx.send(envelope);
                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::ListCheckoutBranches { session_id } => {
                branches::handle_list(self, session_id).await
            }

            ClientCommand::SwitchCheckoutBranch { session_id, branch } => {
                branches::handle_switch(self, session_id, branch).await
            }

            ClientCommand::CreateWorktree {
                session_id,
                label,
                base,
            } => {
                self.checkout_states
                    .lock()
                    .await
                    .insert(session_id.clone(), WorktreeCreationState::Pending);
                let hook = self
                    .create_worktree_hook
                    .lock()
                    .ok()
                    .and_then(|s| s.clone());
                if let Some(hook) = hook
                    && let Err(reason) = hook(&session_id).await
                {
                    self.checkout_states
                        .lock()
                        .await
                        .insert(session_id, WorktreeCreationState::Failed(reason.clone()));
                    return Ok(CommandOutcome::Rejected { reason });
                }

                let store = Arc::clone(&self.store);
                let git_bin = self.config().checkpoints.git_binary.clone();
                let sid_done = session_id.clone();
                let locations = Arc::clone(&self.worktree_locations);
                let res = blocking(move || {
                    let session = store.get_session(&session_id)?;
                    let root = PathBuf::from(&session.workspace_root);
                    let git = match find_git(git_bin.as_deref(), &root) {
                        Ok(g) => g,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let session_short = short_ident(&session_id, "item");
                    let id = match label.as_deref() {
                        Some(l) if !l.trim().is_empty() => format!(
                            "{}-{}",
                            short_ident(l, "item"),
                            &Uuid::new_v4().simple().to_string()[..6]
                        ),
                        _ => format!("wt-{}", &Uuid::new_v4().simple().to_string()[..8]),
                    };
                    let info =
                        match locations.create(git, &root, &session_short, &id, base.as_deref()) {
                            Ok((info, _)) => info,
                            Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                        };
                    let record = WorktreeRecord {
                        id: info.id,
                        session_id,
                        path: info.path.to_string_lossy().into_owned(),
                        branch: info.branch,
                        base_oid: info.base_oid,
                        status: WorktreeStatus::Active,
                        created_at: now_unix_secs(),
                    };
                    store.insert_worktree(&record)?;
                    Ok(CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged {
                        worktree: record.to_summary(0),
                    }))
                })
                .await;
                match &res {
                    Ok(CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged { .. })) => {
                        self.checkout_states.lock().await.remove(&sid_done);
                    }
                    Ok(CommandOutcome::Rejected { reason }) => {
                        self.checkout_states
                            .lock()
                            .await
                            .insert(sid_done, WorktreeCreationState::Failed(reason.clone()));
                    }
                    Err(err) => {
                        self.checkout_states
                            .lock()
                            .await
                            .insert(sid_done, WorktreeCreationState::Failed(err.to_string()));
                    }
                    _ => {
                        self.checkout_states.lock().await.remove(&sid_done);
                    }
                }
                res
            }

            ClientCommand::GetSessionChanges {
                session_id,
                generation,
                path,
            } => changes::handle_get_session_changes(self, session_id, generation, path).await,

            ClientCommand::GetBranchChanges {
                session_id,
                generation,
                branch,
                base,
                file,
            } => {
                changes::handle_get_branch_changes(self, session_id, generation, branch, base, file)
                    .await
            }

            ClientCommand::SetSessionPull {
                session_id,
                key,
                linked,
                source,
            } => {
                pull_requests::handle_set_session_pull(self, session_id, key, linked, source).await
            }

            ClientCommand::GetSessionPulls {
                session_id,
                generation,
                refresh,
            } => {
                pull_requests::handle_get_session_pulls(self, session_id, generation, refresh).await
            }

            ClientCommand::SetPullDiscovery {
                session_id,
                enabled,
            } => pull_requests::handle_set_pull_discovery(self, session_id, enabled).await,

            ClientCommand::GetGitHubAccounts => {
                pull_requests::handle_get_github_accounts(self).await
            }

            ClientCommand::GetGitPreferences { workspace_root } => {
                pull_requests::handle_get_git_preferences(self, workspace_root).await
            }

            ClientCommand::SetRepoPullDiscovery {
                owner,
                repo,
                policy,
            } => pull_requests::handle_set_repo_pull_discovery(self, owner, repo, policy).await,

            ClientCommand::ConfigureGitHubAccount {
                account_id,
                label,
                role,
                token,
            } => {
                pull_requests::handle_configure_github_account(self, account_id, label, role, token)
                    .await
            }

            ClientCommand::SetGitHubWriteRepos { account_id, repos } => {
                pull_requests::handle_set_github_write_repos(self, account_id, repos).await
            }

            ClientCommand::ForgetGitHubAccount { account_id, role } => {
                pull_requests::handle_forget_github_account(self, account_id, role).await
            }

            ClientCommand::GetPullTab {
                request_id,
                pull,
                section,
            } => {
                let page = self
                    .github
                    .pull_tab(&pull, section)
                    .await
                    .map_err(|err| crate::github::map_github_error(&err).1);
                Ok(CommandOutcome::Direct(ServerEvent::PullTab {
                    request_id,
                    page,
                }))
            }
            ClientCommand::GetPullReviewDetails {
                request_id,
                generation,
                target,
                section,
                page,
                per_page,
            } => {
                pull_requests::handle_get_pull_review_details(
                    self, request_id, generation, target, section, page, per_page,
                )
                .await
            }

            ClientCommand::GetPullJobLogExcerpt {
                request_id,
                generation,
                target,
                head_sha,
                run_id,
                run_attempt,
                job_id,
            } => {
                pull_requests::handle_get_pull_job_log_excerpt(
                    self,
                    request_id,
                    generation,
                    target,
                    head_sha,
                    run_id,
                    run_attempt,
                    job_id,
                )
                .await
            }

            ClientCommand::PreviewReviewFeedback {
                request_id,
                target,
                head_sha,
                sources,
            } => {
                pull_requests::handle_preview_review_feedback(
                    self, caller_id, request_id, target, head_sha, sources,
                )
                .await
            }

            ClientCommand::SendReviewFeedback { preview_id } => {
                pull_requests::handle_send_review_feedback(self, caller_id, preview_id).await
            }

            ClientCommand::BuildPullDraft {
                request_id,
                session_id,
                target_repo,
                base_branch,
                head_owner,
                head_repo,
                head_branch,
                existing_pull,
            } => {
                pull_requests::handle_build_pull_draft(
                    self,
                    request_id,
                    session_id,
                    target_repo,
                    base_branch,
                    head_owner,
                    head_repo,
                    head_branch,
                    existing_pull,
                )
                .await
            }

            ClientCommand::PreparePullMutation {
                request_id,
                session_id,
                account_id,
                intent,
            } => {
                pull_requests::handle_prepare_pull_mutation(
                    self, caller_id, request_id, session_id, account_id, intent,
                )
                .await
            }

            ClientCommand::CancelPullMutation { preview_id } => {
                pull_requests::handle_cancel_pull_mutation(self, caller_id, preview_id).await
            }

            ClientCommand::ConfirmPullMutation { preview_id } => {
                pull_requests::handle_confirm_pull_mutation(self, caller_id, preview_id).await
            }

            ClientCommand::ReconcilePullMutation {
                request_id,
                session_id,
                account_id,
                target_repo,
                pull,
                base_branch,
                head_owner,
                head_repo,
                head_branch,
            } => {
                pull_requests::handle_reconcile_pull_mutation(
                    self,
                    caller_id,
                    request_id,
                    session_id,
                    account_id,
                    target_repo,
                    pull,
                    base_branch,
                    head_owner,
                    head_repo,
                    head_branch,
                )
                .await
            }

            ClientCommand::GetToolCallOutput {
                session_id,
                call_id,
                offset_bytes,
                max_bytes,
            } => {
                let store = Arc::clone(&self.store);
                let default_page = self.config().tool_output.page_bytes;
                let max_cap = default_page.min(65_536);
                let budget = if max_bytes == 0 {
                    max_cap
                } else {
                    (max_bytes as usize).clamp(1, max_cap)
                };
                blocking(move || {
                    match store.read_tool_call_output_page(
                        &session_id,
                        &call_id,
                        offset_bytes,
                        budget,
                    ) {
                        Ok(Some(page)) => {
                            Ok(CommandOutcome::Direct(ServerEvent::ToolCallOutputPage {
                                session_id,
                                call_id,
                                content: page.content,
                                offset_bytes: page.offset_bytes,
                                next_offset_bytes: page.next_offset_bytes,
                                retained_bytes: page.retained_bytes,
                                total_bytes: page.total_bytes,
                                truncated_at_capture: page.truncated_at_capture,
                                has_more: page.has_more,
                            }))
                        }
                        Ok(None) => Ok(CommandOutcome::Rejected {
                            reason: format!("tool call output not found for '{call_id}'"),
                        }),
                        Err(err) => Ok(CommandOutcome::Rejected {
                            reason: err.to_string(),
                        }),
                    }
                })
                .await
            }

            ClientCommand::ListWorktrees { session_id } => {
                let store = Arc::clone(&self.store);
                let git_bin = self.config().checkpoints.git_binary.clone();
                blocking(move || {
                    let records = store.list_worktrees(&session_id)?;
                    let mut summaries = Vec::with_capacity(records.len());
                    for rec in records {
                        let changed = if rec.status == WorktreeStatus::Active {
                            let wt_path = Path::new(&rec.path);
                            let trusted =
                                store.worktree_workspace_root(&rec.id).is_ok_and(|root| {
                                    verify_worktree_path(wt_path, Path::new(&root)).is_ok()
                                });
                            if wt_path.is_dir() && trusted {
                                find_git(git_bin.as_deref(), wt_path)
                                    .and_then(|git| {
                                        compute_worktree_diff(&git, wt_path, &rec.base_oid)
                                    })
                                    .map_or(0, |d| u32::try_from(d.len()).unwrap_or(u32::MAX))
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                        summaries.push(rec.to_summary(changed));
                    }
                    Ok(CommandOutcome::Direct(ServerEvent::WorktreeList {
                        worktrees: summaries,
                    }))
                })
                .await
            }

            ClientCommand::GetWorktreeDiff { worktree_id } => {
                let store = Arc::clone(&self.store);
                let git_bin = self.config().checkpoints.git_binary.clone();
                blocking(move || {
                    let rec = match store.get_worktree(&worktree_id) {
                        Ok(r) => r,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let wt_path = Path::new(&rec.path);
                    let root = store.worktree_workspace_root(&rec.id)?;
                    if let Err(reason) = verify_worktree_path(wt_path, Path::new(&root)) {
                        return Ok(CommandOutcome::Rejected { reason });
                    }
                    let git = match find_git(git_bin.as_deref(), wt_path) {
                        Ok(g) => g,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let diffs = match compute_worktree_diff(&git, wt_path, &rec.base_oid) {
                        Ok(d) => d,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let files = diffs.into_iter().map(to_protocol_file_diff).collect();
                    Ok(CommandOutcome::Direct(ServerEvent::DiffUpdated {
                        worktree_id,
                        files,
                    }))
                })
                .await
            }

            ClientCommand::ApplyWorktreeHunks {
                worktree_id,
                selected_hunk_ids,
            } => {
                let store = Arc::clone(&self.store);
                let git_bin = self.config().checkpoints.git_binary.clone();
                let checkpoints = self.checkpoints.clone();
                let write_lock = Arc::clone(&self.write_lock);
                let claims = Arc::clone(&store);
                let id = worktree_id.clone();
                let claimed = blocking(move || {
                    let rec = match claims.get_worktree(&id) {
                        Ok(r) => r,
                        Err(err) => return Ok(Err(err.to_string())),
                    };
                    if rec.status != WorktreeStatus::Active {
                        return Ok(Err(format!("worktree {id} was already merged or removed")));
                    }
                    let session = claims.get_session(&rec.session_id)?;
                    // Coordinate with active turns and rewinds in the target workspace.
                    let turn_guard = match checkpoints.as_ref() {
                        Some(service) => match service.try_begin_turn(&session.workspace_root) {
                            Some(guard) => Some(guard),
                            None => {
                                return Ok(Err(
                                    "workspace is busy with a turn or rewind; try again"
                                        .to_string(),
                                ));
                            }
                        },
                        None => None,
                    };
                    Ok(Ok((rec, session, turn_guard)))
                })
                .await?;
                let (rec, session, turn_guard) = match claimed {
                    Ok(claimed) => claimed,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                if let Some(reason) = self
                    .check_pre_merge_gates(&rec.session_id, &session.workspace_root, &worktree_id)
                    .await?
                {
                    return Ok(CommandOutcome::Rejected { reason });
                }
                // The merged files may contain settings that a running server would
                // act on.
                let pause = match &self.lsp {
                    Some(lsp) => Some(lsp.pause(Path::new(&session.workspace_root)).await),
                    None => None,
                };
                let _wl_guard = write_lock.lock().await;
                blocking(move || {
                    let _guards = (pause, turn_guard);
                    // Another client can have merged it while this one waited for the lock.
                    if store.get_worktree(&worktree_id)?.status != WorktreeStatus::Active {
                        return Ok(CommandOutcome::Rejected {
                            reason: format!("worktree {worktree_id} was already merged or removed"),
                        });
                    }
                    let wt_path = Path::new(&rec.path);
                    if let Err(reason) =
                        verify_worktree_path(wt_path, Path::new(&session.workspace_root))
                    {
                        return Ok(CommandOutcome::Rejected { reason });
                    }
                    let git = match find_git(git_bin.as_deref(), wt_path) {
                        Ok(g) => g,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    // The paths of the diff start at the top of the repository, and the
                    // workspace can be a folder below it.
                    let root = PathBuf::from(&session.workspace_root);
                    let manager = match WorktreeManager::new(git.clone(), root) {
                        Ok(m) => m,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let target_root = manager.repo_root();
                    let diffs = match compute_worktree_diff(&git, wt_path, &rec.base_oid) {
                        Ok(d) => d,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let selected: HashSet<String> = selected_hunk_ids.into_iter().collect();
                    let report = match apply_selected_hunks(target_root, wt_path, &diffs, &selected)
                    {
                        Ok(r) => r,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let all_hunk_ids: HashSet<String> = diffs
                        .iter()
                        .flat_map(|d| d.hunks.iter().map(|h| h.id.clone()))
                        .collect();
                    let remaining_hunks = all_hunk_ids.difference(&selected).count();
                    let mut applied_hunk_ids: Vec<String> =
                        all_hunk_ids.intersection(&selected).cloned().collect();
                    applied_hunk_ids.sort_unstable();
                    if report.applied_hunks > 0 && remaining_hunks == 0 {
                        store.update_worktree_status(&worktree_id, WorktreeStatus::Merged)?;
                    }
                    Ok(CommandOutcome::Direct(ServerEvent::WorktreeMerged {
                        worktree_id,
                        applied_files: report.applied_files,
                        applied_hunks: report.applied_hunks,
                        applied_hunk_ids,
                    }))
                })
                .await
            }

            ClientCommand::RemoveWorktree { worktree_id, force } => {
                let store = Arc::clone(&self.store);
                let uses = Arc::clone(&self.worktree_uses);
                let git_bin = self.config().checkpoints.git_binary.clone();
                blocking(move || {
                    let rec = match store.get_worktree(&worktree_id) {
                        Ok(r) => r,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    // Held until the store has recorded the removal.
                    let _claim = match uses.claim(&rec.id, Path::new(&rec.path)) {
                        Ok(claim) => claim,
                        Err(reason) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: format!("the worktree cannot be removed: {reason}"),
                            });
                        }
                    };
                    if let Some(reason) = store.worktree_active_use_reason(&rec.id, &rec.path)? {
                        return Ok(CommandOutcome::Rejected {
                            reason: format!("the worktree cannot be removed: {reason}"),
                        });
                    }
                    let root = PathBuf::from(store.worktree_workspace_root(&rec.id)?);
                    let git = match find_git(git_bin.as_deref(), &root) {
                        Ok(g) => g,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    let mgr = match WorktreeManager::new(git, root) {
                        Ok(m) => m,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: err.to_string(),
                            });
                        }
                    };
                    if let Err(err) = mgr.remove(&rec.id, Path::new(&rec.path), force) {
                        return Ok(CommandOutcome::Rejected {
                            reason: err.to_string(),
                        });
                    }
                    let updated =
                        store.update_worktree_status(&worktree_id, WorktreeStatus::Discarded)?;
                    Ok(CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged {
                        worktree: updated.to_summary(0),
                    }))
                })
                .await
            }

            ClientCommand::GetSettings => self.get_settings().await,

            ClientCommand::UpdateSettings {
                raw_toml,
                expected_sha256,
            } => self.update_settings(raw_toml, expected_sha256).await,

            ClientCommand::SetProviderApiKey { provider, api_key } => {
                self.set_provider_api_key(provider, Some(api_key)).await
            }

            ClientCommand::DeleteProviderApiKey { provider } => {
                self.set_provider_api_key(provider, None).await
            }

            ClientCommand::ToggleSkill {
                skill_id,
                enabled,
                workspace_root,
            } => self.toggle_skill(skill_id, enabled, workspace_root).await,

            ClientCommand::SaveSkill {
                name,
                content,
                expected_sha256,
            } => self.save_skill(name, content, expected_sha256).await,

            ClientCommand::GetSkillContent {
                name,
                workspace_root,
            } => {
                self.get_skill_content(name, workspace_root, allow_privileged)
                    .await
            }

            ClientCommand::GetAuditLog { session_id, limit } => {
                self.get_audit_log(session_id, limit).await
            }

            ClientCommand::GetDiskUsage { workspace_root } => {
                self.get_disk_usage(workspace_root).await
            }

            ClientCommand::CleanupOrphanWorktrees { workspace_root } => {
                self.clean_up_orphan_worktrees(workspace_root).await
            }

            ClientCommand::SwitchBackend {
                session_id,
                target_backend,
                target_model,
                target_acp_agent,
                target_reasoning_effort,
                reason,
                target_account,
            } => {
                self.switch_backend(
                    session_id,
                    target_backend,
                    target_model,
                    target_acp_agent,
                    target_reasoning_effort,
                    reason,
                    target_account,
                )
                .await
            }

            ClientCommand::CheckProviderHealth => {
                let config = self.config.current();
                let default_backend = config
                    .routing
                    .default_backend
                    .unwrap_or(self.default_backend);
                let secrets = self.settings.as_ref().map(SettingsSource::secrets);
                let rate_limits = Arc::clone(&self.rate_limits);
                let workspace_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                let mut providers = blocking(move || {
                    Ok(evaluate_provider_health(
                        &config,
                        default_backend,
                        secrets.as_deref(),
                        &rate_limits,
                        &workspace_root,
                        now_unix_secs(),
                    ))
                })
                .await?;
                if let Some(sign_in) = &self.sign_in {
                    // Probes start first, so this reply says that a check is running.
                    if allow_privileged {
                        if let Some(change) = self.settings_change() {
                            let sign_in = Arc::clone(sign_in);
                            blocking(move || {
                                // CLIs count as checking before an API listing can report.
                                let probes = sign_in.claim_all_probes();
                                sign_in.refresh_api_models(&change, true);
                                sign_in.announce_models();
                                for (backend, account, generation) in probes {
                                    sign_in.run_probe(
                                        backend,
                                        account,
                                        generation,
                                        Some(change.clone()),
                                    );
                                }
                                Ok(())
                            })
                            .await?;
                        } else {
                            sign_in.announce_models();
                            sign_in.spawn_probes(None);
                        }
                    }
                    sign_in.apply_cached_sign_in(&mut providers);
                }
                Ok(CommandOutcome::Direct(ServerEvent::ProviderHealthUpdated {
                    providers,
                }))
            }

            ClientCommand::GetWorkspaceTrust { workspace } => {
                self.with_workspace(workspace, |store, root| {
                    Ok(WorkspaceTrust::evaluate(store, root))
                })
                .await
            }

            ClientCommand::TrustWorkspace {
                workspace,
                bundle_sha256,
            } => {
                self.with_workspace(workspace, move |store, root| {
                    WorkspaceTrust::grant(store, root, &bundle_sha256)
                })
                .await
            }

            ClientCommand::RevokeWorkspaceTrust { workspace } => {
                let outcome = self
                    .with_workspace(workspace, WorkspaceTrust::revoke)
                    .await?;
                if let CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
                    ref workspace_root,
                    ..
                }) = outcome
                {
                    if let Some(extensions) = &self.extensions {
                        extensions.withdraw_project(Path::new(workspace_root)).await;
                    }
                    if let Some(lsp) = &self.lsp {
                        lsp.stop_workspace(Path::new(workspace_root)).await;
                    }
                }
                Ok(outcome)
            }

            ClientCommand::ListCheckpoints { session_id } => {
                let store = Arc::clone(&self.store);
                blocking(move || {
                    let checkpoints = store
                        .list_checkpoints(&session_id)?
                        .iter()
                        .map(CheckpointRecord::to_summary)
                        .collect();
                    Ok(CommandOutcome::Direct(ServerEvent::CheckpointList {
                        session_id,
                        checkpoints,
                    }))
                })
                .await
            }

            ClientCommand::RestoreCheckpoint {
                session_id,
                checkpoint_id,
            } => {
                let shared = self.shared();
                let Some(service) = shared.checkpoints() else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "checkpoints are disabled".to_string(),
                    });
                };
                Ok(
                    match shared.rewind(service, &session_id, &checkpoint_id).await {
                        Ok(()) => CommandOutcome::Accepted {
                            session_id: Some(session_id),
                        },
                        Err(reason) => CommandOutcome::Rejected {
                            reason: redact_secrets(&reason),
                        },
                    },
                )
            }

            ClientCommand::CompactSession { session_id } => {
                let store = Arc::clone(&self.store);
                let sid_check = session_id.clone();
                let session = match blocking(move || store.get_session(&sid_check)).await {
                    Ok(session) => session,
                    Err(err) => {
                        return Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        });
                    }
                };
                if session.active_backend != BackendKind::Native {
                    return Ok(CommandOutcome::Rejected {
                        reason: format!(
                            "{} manages its own context",
                            session.active_backend.as_str()
                        ),
                    });
                }
                // A summary is a model call, so it follows the same rule as a turn.
                if let Some(off) =
                    self.config()
                        .off_provider(BackendKind::Native, session.model.as_deref(), None)
                    && !self.chat_keeps(&session, &off).await?
                {
                    return Ok(CommandOutcome::Rejected {
                        reason: off.off_reason(),
                    });
                }
                let Some(backend) = self.backends.get(BackendKind::Native) else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "backend 'native' is not registered".to_string(),
                    });
                };

                let root_use = match self.use_root(&session.workspace_root).await? {
                    Ok(root_use) => root_use,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                let workspace_guard = match &self.checkpoints {
                    Some(service) => {
                        let service = Arc::clone(service);
                        let root = session.workspace_root.clone();
                        let guard = blocking(move || Ok(service.try_begin_turn(&root))).await?;
                        if guard.is_none() {
                            return Ok(CommandOutcome::Rejected {
                                reason: "this workspace is being rewound; try again".to_string(),
                            });
                        }
                        guard
                    }
                    None => None,
                };

                let _enqueue_guard = self.enqueue_lock.lock().await;
                let store = Arc::clone(&self.store);
                let sid_seq = session_id.clone();
                let bound_seq = match blocking(move || {
                    store.with_conn(|conn| {
                        let last_seq: i64 = conn.query_row(
                            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE session_id = ?1",
                            [&sid_seq],
                            |row| row.get(0),
                        )?;
                        Ok(u64::try_from(last_seq).unwrap_or(0).saturating_add(1))
                    })
                })
                .await
                {
                    Ok(seq) => seq,
                    Err(err) => {
                        return Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        });
                    }
                };

                let SessionQueue {
                    queue_tx,
                    busy,
                    user_stop,
                } = self.ensure_session_worker(&session_id).await;
                let work_guard = WorkGuard {
                    _workspace: workspace_guard,
                    _busy: busy,
                    _worktree: None,
                    _root: root_use,
                };
                queue_tx
                    .send(QueuedWork::Compact {
                        backend,
                        bound_seq,
                        user_stop,
                        work_guard,
                    })
                    .map_err(|_| {
                        CoreError::Internal("session turn worker closed unexpectedly".to_string())
                    })?;
                drop(_enqueue_guard);

                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::PinContext { session_id, source } => {
                let store = Arc::clone(&self.store);
                let broker = Arc::clone(&self.broker);
                blocking(move || {
                    let session = match store.get_session(&session_id) {
                        Ok(s) => s,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: redact_secrets(&err.to_string()),
                            });
                        }
                    };
                    let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
                    let latest_globs =
                        match store.latest_workspace_protected_globs(&session.workspace_root) {
                            Ok(globs) => globs,
                            Err(err) => {
                                return Ok(CommandOutcome::Rejected {
                                    reason: redact_secrets(&err.to_string()),
                                });
                            }
                        };
                    let protected_globs = workspace_globs(&broker, &trust, latest_globs);

                    let checked = match pins::check_pin(
                        Path::new(&session.workspace_root),
                        source,
                        &protected_globs,
                    ) {
                        Ok(s) => s,
                        Err(reason) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: redact_secrets(&reason),
                            });
                        }
                    };
                    match store.add_pin(&session_id, checked) {
                        Ok(pins) => Ok(CommandOutcome::Direct(ServerEvent::PinnedContext {
                            session_id,
                            pins,
                        })),
                        Err(err) => Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        }),
                    }
                })
                .await
            }

            ClientCommand::UnpinContext { session_id, pin_id } => {
                let store = Arc::clone(&self.store);
                blocking(move || match store.remove_pin(&session_id, &pin_id) {
                    Ok(pins) => Ok(CommandOutcome::Direct(ServerEvent::PinnedContext {
                        session_id,
                        pins,
                    })),
                    Err(err) => Ok(CommandOutcome::Rejected {
                        reason: redact_secrets(&err.to_string()),
                    }),
                })
                .await
            }

            ClientCommand::ListPins { session_id } => {
                let store = Arc::clone(&self.store);
                blocking(move || match store.pins(&session_id) {
                    Ok(pins) => Ok(CommandOutcome::Direct(ServerEvent::PinnedContext {
                        session_id,
                        pins,
                    })),
                    Err(err) => Ok(CommandOutcome::Rejected {
                        reason: redact_secrets(&err.to_string()),
                    }),
                })
                .await
            }

            ClientCommand::SaveMemory {
                session_id,
                scope,
                content,
            } => {
                let store = Arc::clone(&self.store);
                blocking(move || {
                    let session = match store.get_session(&session_id) {
                        Ok(s) => s,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: redact_secrets(&err.to_string()),
                            });
                        }
                    };
                    let new = NewMemory {
                        scope,
                        workspace_root: &session.workspace_root,
                        content: &content,
                        provenance: MemoryProvenance::User,
                        approved_by_user: true,
                        source_session_id: Some(&session_id),
                    };
                    match store.save_memory(&new) {
                        Ok(memory) => Ok(CommandOutcome::Direct(ServerEvent::MemoryChanged {
                            change: MemoryChange::Saved,
                            memory,
                        })),
                        Err(err) => Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        }),
                    }
                })
                .await
            }

            ClientCommand::ApproveMemory {
                session_id,
                memory_id,
            } => {
                let store = Arc::clone(&self.store);
                blocking(move || {
                    let session = match store.get_session(&session_id) {
                        Ok(s) => s,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: redact_secrets(&err.to_string()),
                            });
                        }
                    };
                    match store.approve_memory(&session.workspace_root, &memory_id) {
                        Ok(memory) => Ok(CommandOutcome::Direct(ServerEvent::MemoryChanged {
                            change: MemoryChange::Approved,
                            memory,
                        })),
                        Err(err) => Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        }),
                    }
                })
                .await
            }

            ClientCommand::DeleteMemory {
                session_id,
                memory_id,
            } => {
                let store = Arc::clone(&self.store);
                blocking(move || {
                    let session = match store.get_session(&session_id) {
                        Ok(s) => s,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: redact_secrets(&err.to_string()),
                            });
                        }
                    };
                    match store.delete_memory(&session.workspace_root, &memory_id) {
                        Ok(memory) => Ok(CommandOutcome::Direct(ServerEvent::MemoryChanged {
                            change: MemoryChange::Deleted,
                            memory,
                        })),
                        Err(err) => Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        }),
                    }
                })
                .await
            }

            ClientCommand::ListMemories { session_id, query } => {
                let store = Arc::clone(&self.store);
                blocking(move || {
                    let session = match store.get_session(&session_id) {
                        Ok(s) => s,
                        Err(err) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: redact_secrets(&err.to_string()),
                            });
                        }
                    };
                    match store.find_memories(&session.workspace_root, query.as_deref(), 100) {
                        Ok(memories) => {
                            Ok(CommandOutcome::Direct(ServerEvent::MemoryList { memories }))
                        }
                        Err(err) => Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        }),
                    }
                })
                .await
            }

            ClientCommand::GetUsage { session_id, days } => {
                let days = days.clamp(1, 3650);
                let since_unix =
                    now_unix_secs().saturating_sub(i64::from(days).saturating_mul(86_400));
                let store = Arc::clone(&self.store);
                blocking(
                    move || match store.usage_totals(session_id.as_deref(), since_unix) {
                        Ok(rows) => Ok(CommandOutcome::Direct(ServerEvent::UsageReport {
                            days,
                            rows,
                        })),
                        Err(err) => Ok(CommandOutcome::Rejected {
                            reason: redact_secrets(&err.to_string()),
                        }),
                    },
                )
                .await
            }

            ClientCommand::SendSideChatMessage {
                session_id,
                content,
                fresh,
                thread_id,
                quote,
                target,
            } => {
                self.ask_side_question(session_id, content, fresh, thread_id, quote, target)
                    .await
            }

            ClientCommand::CancelSideChat {
                session_id,
                question_seq,
            } => Ok(self.cancel_side_question(session_id, question_seq)),

            ClientCommand::PromoteSideChatToMain {
                session_id,
                question_seq,
            } => self.promote_side_answer(session_id, question_seq).await,

            ClientCommand::ListExtensions { session_id } => self.list_extensions(session_id).await,

            ClientCommand::GetConnections {
                request_id,
                session_id,
            } => self.get_connections(request_id, session_id).await,

            ClientCommand::CheckConnectionSetup {
                request_id,
                key,
                expected_revision,
            } => {
                self.check_connection_setup(request_id, key, expected_revision)
                    .await
            }

            ClientCommand::UpdateConnection {
                request_id,
                action,
                expected_revision,
            } => {
                self.update_connection(request_id, action, expected_revision)
                    .await
            }

            ClientCommand::RestartMcpServer { session_id, server } => {
                self.restart_server(session_id, server).await
            }

            ClientCommand::SpawnAgent {
                session_id,
                prompt,
                backend,
                model,
                acp_agent,
                read_only,
            } => {
                self.handle_spawn_agent(session_id, prompt, backend, model, acp_agent, read_only)
                    .await
            }

            ClientCommand::ListSubagents { session_id } => {
                let store = Arc::clone(&self.store);
                let sid = session_id.clone();
                let records = blocking(move || match sid {
                    Some(id) => store.list_agents_for_session(&id),
                    None => store.list_recent_agents(100),
                })
                .await?;
                let agents = records
                    .iter()
                    .map(crate::store::AgentRecord::to_summary)
                    .collect();
                Ok(CommandOutcome::Direct(ServerEvent::SubagentList {
                    session_id,
                    agents,
                }))
            }

            ClientCommand::CancelAgent {
                session_id,
                agent_id,
            } => {
                let store = Arc::clone(&self.store);
                let aid = agent_id.clone();
                let record = blocking(move || store.get_agent(&aid)).await?;
                if record.session_id != session_id {
                    return Err(CoreError::InvalidData(format!(
                        "agent '{agent_id}' does not belong to session '{session_id}'"
                    )));
                }
                self.orchestrator.cancel_agent(&session_id, &agent_id);
                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::EnqueueTask {
                workspace_root,
                prompt,
                backend,
                model,
                acp_agent,
                isolation,
                autonomy_mode,
                verification_gate,
            } => {
                if let Some(reason) =
                    self.refuse_task(backend, model.as_deref(), acp_agent.as_deref())
                {
                    return Ok(CommandOutcome::Rejected { reason });
                }
                if matches!(
                    backend,
                    Some(BackendKind::Claude | BackendKind::Codex | BackendKind::Acp)
                ) || backend.is_none()
                {
                    let _ = self.ensure_bridge().await;
                }
                let _task = self
                    .queue
                    .enqueue(EnqueueTaskRequest {
                        workspace_root,
                        prompt,
                        backend,
                        model,
                        acp_agent,
                        isolation,
                        autonomy_mode,
                        verification_gate,
                    })
                    .await?;
                let tasks = self.queue.list().await?;
                Ok(CommandOutcome::Direct(ServerEvent::TaskQueueUpdated {
                    tasks,
                }))
            }

            ClientCommand::ListTasks => {
                let tasks = self.queue.list().await?;
                Ok(CommandOutcome::Direct(ServerEvent::TaskQueueUpdated {
                    tasks,
                }))
            }

            ClientCommand::CancelTask { task_id } => {
                let _ = self.queue.cancel(&task_id).await?;
                let tasks = self.queue.list().await?;
                Ok(CommandOutcome::Direct(ServerEvent::TaskQueueUpdated {
                    tasks,
                }))
            }

            ClientCommand::RequestCrossReview {
                session_id,
                worktree_id,
                reviewer_backend,
                reviewer_model,
            } => {
                self.handle_request_cross_review(
                    session_id,
                    worktree_id,
                    reviewer_backend,
                    reviewer_model,
                )
                .await
            }

            ClientCommand::AddressReviewFindings {
                session_id,
                review_id,
            } => {
                self.handle_address_review_findings(session_id, review_id)
                    .await
            }

            ClientCommand::SearchSessions { query, limit } => {
                let store = Arc::clone(&self.store);
                let q = query.clone();
                let matches = blocking(move || store.search_sessions(&q, limit)).await?;
                Ok(CommandOutcome::Direct(ServerEvent::SessionSearchResults {
                    query,
                    matches,
                }))
            }

            ClientCommand::ResolveMentionQuery {
                session_id,
                query,
                limit,
            } => {
                let store = Arc::clone(&self.store);
                let broker = Arc::clone(&self.broker);
                let (workspace_root, globs) = blocking(move || {
                    let session = store.get_session(&session_id)?;
                    let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
                    let latest_globs =
                        store.latest_workspace_protected_globs(&session.workspace_root)?;
                    let globs = workspace_globs(&broker, &trust, latest_globs);
                    Ok((session.workspace_root, globs))
                })
                .await?;
                let symbols = self.backends.symbol_indexes();
                let items = crate::mentions::suggest_mentions(
                    Path::new(&workspace_root),
                    &query,
                    limit,
                    &symbols,
                    self.extensions.as_deref(),
                    &globs,
                )
                .await;
                Ok(CommandOutcome::Direct(ServerEvent::MentionSuggestions {
                    query,
                    items,
                }))
            }

            ClientCommand::GetWorkspaceInfo { workspace_root } => {
                let git_bin = self.config().checkpoints.git_binary.clone();
                let root = workspace_root.clone();
                let (hostname, is_git_repo, git_branch) = blocking(move || {
                    let hostname = current_hostname();
                    let root_path = Path::new(&root);
                    let (is_git_repo, git_branch) = find_git(git_bin.as_deref(), root_path)
                        .map_or((false, None), |git| workspace_git_info(&git, root_path));
                    Ok((hostname, is_git_repo, git_branch))
                })
                .await?;
                Ok(CommandOutcome::Direct(ServerEvent::WorkspaceInfo {
                    workspace_root,
                    hostname,
                    git_branch,
                    is_git_repo,
                }))
            }

            ClientCommand::ListWorkspaceFiles {
                session_id,
                path,
                request_id,
            } => {
                let store = Arc::clone(&self.store);
                let broker = Arc::clone(&self.broker);
                let sid = session_id.clone();
                let lookup = Arc::clone(&store);
                let session = blocking(move || lookup.get_session(&sid)).await?;
                let checkout = match self.resolve_session_worktree(&session).await {
                    Ok(worktree) => worktree,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                let req_path = path.clone();
                let result = blocking(move || {
                    let root = checkout.as_ref().map_or_else(
                        || Path::new(&session.workspace_root),
                        |(dir, _)| dir.as_path(),
                    );
                    let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
                    let latest_globs =
                        store.latest_workspace_protected_globs(&session.workspace_root)?;
                    let globs = workspace_globs(&broker, &trust, latest_globs);
                    Ok(list_workspace_directory(
                        root,
                        req_path.as_deref(),
                        &broker,
                        &trust.policy.overlay,
                        &globs,
                    ))
                })
                .await?;
                match result {
                    Ok((norm_path, entries)) => {
                        Ok(CommandOutcome::Direct(ServerEvent::WorkspaceFileList {
                            session_id,
                            path: norm_path,
                            entries,
                            request_id,
                        }))
                    }
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::ReadWorkspaceFile {
                session_id,
                path,
                start_line,
                end_line,
                request_id,
            } => {
                let store = Arc::clone(&self.store);
                let broker = Arc::clone(&self.broker);
                let sid = session_id.clone();
                let lookup = Arc::clone(&store);
                let session = blocking(move || lookup.get_session(&sid)).await?;
                let checkout = match self.resolve_session_worktree(&session).await {
                    Ok(worktree) => worktree,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                let req_path = path.clone();
                let result = blocking(move || {
                    let root = checkout.as_ref().map_or_else(
                        || Path::new(&session.workspace_root),
                        |(dir, _)| dir.as_path(),
                    );
                    let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
                    let latest_globs =
                        store.latest_workspace_protected_globs(&session.workspace_root)?;
                    let globs = workspace_globs(&broker, &trust, latest_globs);
                    Ok(read_workspace_file_bounded(
                        root,
                        &req_path,
                        start_line,
                        end_line,
                        &broker,
                        &trust.policy.overlay,
                        &globs,
                    ))
                })
                .await?;
                match result {
                    Ok(file_read) => {
                        Ok(CommandOutcome::Direct(ServerEvent::WorkspaceFileContent {
                            session_id,
                            // As requested, which is how the client recognizes the answer. A
                            // link inside the workspace would resolve to another path.
                            path,
                            start_line: file_read.start_line,
                            total_lines: file_read.total_lines,
                            truncated: file_read.truncated,
                            content: file_read.content,
                            request_id,
                        }))
                    }
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::StartTerminal {
                session_id,
                cols,
                rows,
            } => {
                if let Err(reason) = crate::terminal::validate_dimensions(cols, rows) {
                    return Ok(CommandOutcome::Rejected { reason });
                }
                let store = Arc::clone(&self.store);
                let base_sid = session_id
                    .split("--term-")
                    .next()
                    .unwrap_or(&session_id)
                    .to_string();
                let session = blocking(move || store.get_session(&base_sid)).await?;
                let worktree = match self.resolve_session_worktree(&session).await {
                    Ok(wt) => wt,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                let root_use = match self.use_root(&session.workspace_root).await? {
                    Ok(root_use) => root_use,
                    Err(reason) => return Ok(CommandOutcome::Rejected { reason }),
                };
                let (cwd, worktree_use) = match worktree {
                    Some((wt_dir, wt_use)) => (wt_dir, Some(wt_use)),
                    None => (PathBuf::from(&session.workspace_root), None),
                };
                let policy = self.terminal_sandbox_policy(&cwd, &session_id);
                let (on_spawn, forget_pid) = self.process_callbacks();
                // The terminal keeps this callback until its shell has ended.
                let on_pid_exit: PidCallback = Arc::new(move |pid| {
                    let _ = &root_use;
                    let _ = &worktree_use;
                    forget_pid(pid);
                });
                let terminals = Arc::clone(&self.terminals);
                let runtime = tokio::runtime::Handle::current();
                let sid_start = session_id.clone();
                let configured_shell = self.config.current().terminal.shell.clone();
                let started = blocking(move || {
                    Ok(terminals.start(
                        &sid_start,
                        &cwd,
                        cols,
                        rows,
                        configured_shell.as_deref(),
                        &policy,
                        on_spawn,
                        on_pid_exit,
                        runtime,
                    ))
                })
                .await?;
                match started {
                    Ok(snapshot) => Ok(CommandOutcome::Direct(snapshot.into_event(session_id))),
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::GetTerminalInfo => {
                let (detected_shells, default_shell_label) = blocking(move || {
                    Ok((
                        crate::terminal::detect_shells(),
                        crate::terminal::default_shell_label(),
                    ))
                })
                .await?;
                Ok(CommandOutcome::Direct(ServerEvent::TerminalInfo {
                    detected_shells,
                    default_shell_label,
                }))
            }

            ClientCommand::SetWindowFocus { focused } => {
                self.queue.set_caller_focus(caller_id.0, focused);
                Ok(CommandOutcome::Accepted { session_id: None })
            }

            ClientCommand::RunTerminalInput { session_id, data } => {
                match self.terminals.write_input(&session_id, data.expose()) {
                    Ok(()) => Ok(CommandOutcome::Accepted {
                        session_id: Some(session_id),
                    }),
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::ResizeTerminal {
                session_id,
                cols,
                rows,
            } => {
                if let Err(reason) = crate::terminal::validate_dimensions(cols, rows) {
                    return Ok(CommandOutcome::Rejected { reason });
                }
                let terminals = Arc::clone(&self.terminals);
                let sid = session_id.clone();
                let res = blocking(move || Ok(terminals.resize(&sid, cols, rows))).await?;
                match res {
                    Ok(()) => Ok(CommandOutcome::Accepted {
                        session_id: Some(session_id),
                    }),
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::CloseTerminal { session_id } => {
                let terminals = Arc::clone(&self.terminals);
                let sid = session_id.clone();
                blocking(move || {
                    terminals.close(&sid);
                    Ok(())
                })
                .await?;
                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::GetProfileStats { days } => {
                let store = Arc::clone(&self.store);
                let stats = blocking(move || {
                    crate::profile::compute_profile_stats(&store, days, now_unix_secs())
                })
                .await?;
                Ok(CommandOutcome::Direct(ServerEvent::ProfileStatsReport {
                    stats,
                }))
            }

            ClientCommand::CheckForUpdate => {
                let Some(updates) = self.updates.clone() else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "this program cannot check for updates".to_string(),
                    });
                };
                // A request can take a while, and the caller's connection must not wait.
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    if let Some(event) = updates.check_on_request().await {
                        publish(&tx, event);
                    }
                });
                Ok(CommandOutcome::Accepted { session_id: None })
            }

            // The daemon answers this itself and never passes it on.
            ClientCommand::ShutdownDaemon { .. } => Ok(CommandOutcome::Rejected {
                reason: "There is no daemon to stop.".to_string(),
            }),

            ClientCommand::StartProviderLogin {
                backend,
                method,
                session_id,
                account,
            } => {
                let Some(sign_in) = &self.sign_in else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "Provider sign-in is not enabled.".to_string(),
                    });
                };
                let lookup_root = if let Some(sid) = session_id {
                    let store = Arc::clone(&self.store);
                    match blocking(move || store.get_session(&sid)).await {
                        Ok(session) => Some(PathBuf::from(session.workspace_root)),
                        Err(CoreError::SessionNotFound(_)) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: "Unknown session.".to_string(),
                            });
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    None
                };
                match sign_in
                    .start_login(
                        backend,
                        method,
                        account,
                        lookup_root,
                        caller_id,
                        self.settings_change(),
                    )
                    .await
                {
                    Ok(status) => Ok(CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated {
                        status,
                    })),
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::CheckCliUpdates => {
                let Some(sign_in) = &self.sign_in else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "this program cannot check for CLI updates".to_string(),
                    });
                };
                sign_in.check_updates(self.settings_change());
                Ok(CommandOutcome::Accepted { session_id: None })
            }

            ClientCommand::StartProviderSetup { backend, command } => {
                let Some(sign_in) = &self.sign_in else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "Installing provider CLIs is not enabled.".to_string(),
                    });
                };
                match sign_in
                    .start_setup(backend, &command, caller_id, self.settings_change())
                    .await
                {
                    Ok(status) => Ok(CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated {
                        status,
                    })),
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::GetProviderLoginPrompt { login_id } => {
                let Some(sign_in) = &self.sign_in else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "Provider sign-in is not enabled.".to_string(),
                    });
                };
                match sign_in.get_prompt(&login_id, caller_id) {
                    Ok(PromptReply::Prompt(prompt)) => {
                        Ok(CommandOutcome::Direct(ServerEvent::ProviderLoginPrompt {
                            login_id,
                            url: prompt.url,
                            user_code: prompt.user_code,
                        }))
                    }
                    Ok(PromptReply::Over(status)) => {
                        Ok(CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated {
                            status,
                        }))
                    }
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::CancelProviderLogin { login_id } => {
                let Some(sign_in) = &self.sign_in else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "Provider sign-in is not enabled.".to_string(),
                    });
                };
                match sign_in.cancel_login(&login_id) {
                    Ok(status) => Ok(CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated {
                        status,
                    })),
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            ClientCommand::SignOutProvider {
                backend,
                session_id,
                account,
            } => {
                let Some(sign_in) = &self.sign_in else {
                    return Ok(CommandOutcome::Rejected {
                        reason: "Provider sign-in is not enabled.".to_string(),
                    });
                };
                let lookup_root = if let Some(sid) = session_id {
                    let store = Arc::clone(&self.store);
                    match blocking(move || store.get_session(&sid)).await {
                        Ok(session) => Some(PathBuf::from(session.workspace_root)),
                        Err(CoreError::SessionNotFound(_)) => {
                            return Ok(CommandOutcome::Rejected {
                                reason: "Unknown session.".to_string(),
                            });
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    None
                };
                match sign_in
                    .start_sign_out(
                        backend,
                        account,
                        lookup_root,
                        caller_id,
                        self.settings_change(),
                    )
                    .await
                {
                    Ok(status) => Ok(CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated {
                        status,
                    })),
                    Err(reason) => Ok(CommandOutcome::Rejected { reason }),
                }
            }

            command @ (ClientCommand::BrowserNavigate { .. }
            | ClientCommand::OpenBrowserTab { .. }
            | ClientCommand::SearchBrowser { .. }
            | ClientCommand::BrowserUserInput { .. }
            | ClientCommand::BrowserTakeover { .. }
            | ClientCommand::WatchBrowser { .. }
            | ClientCommand::ResizeBrowser { .. }
            | ClientCommand::CloseBrowser { .. }
            | ClientCommand::ClearBrowserProfile { .. }
            | ClientCommand::GetBrowserInfo { .. }
            | ClientCommand::GetBrowserHistory { .. }
            | ClientCommand::DeleteBrowserHistoryEntry { .. }
            | ClientCommand::ClearBrowserHistory { .. }) => {
                self.handle_browser_command(command).await
            }
        }
    }

    /// Builds the sandbox policy for an interactive terminal in `cwd`.
    fn terminal_sandbox_policy(&self, cwd: &Path, session_id: &str) -> SandboxPolicy {
        let settings = &self.config().sandbox;
        let mut policy = build_terminal_sandbox_policy(settings, cwd, &self.state_dir, session_id);
        // The bridge is for agents, not for the user's shell.
        self.sandbox_network.apply(settings, None, &mut policy);
        policy
    }

    async fn list_extensions(&self, session_id: String) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let extensions = self.extensions.clone();
        let config_dir = self.config_dir.clone();
        blocking(move || {
            let session = store.get_session(&session_id)?;
            let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
            let (mut servers, mut plugins, mut skills) = (Vec::new(), Vec::new(), Vec::new());
            if let (Some(extensions), Some(config_dir)) = (extensions, config_dir) {
                (servers, plugins) = extensions.list(&trust);
                skills = list_skills(&SkillSources {
                    workspace_root: Path::new(&session.workspace_root),
                    config_dir: &config_dir,
                    plugin_dirs: &extensions.skill_dirs(),
                    project_allowed: !trust.state.is_restricted(),
                    disabled: &DisabledSkills::load(&store, &session.workspace_root)?,
                });
            }
            Ok(CommandOutcome::Direct(ServerEvent::ExtensionList {
                servers,
                plugins,
                skills,
            }))
        })
        .await
    }

    /// Starts the restart and returns. A start can take a minute, and the connection of the
    /// client must not wait for it. The result arrives as an `ExtensionNotice`.
    async fn restart_server(
        &self,
        session_id: String,
        server: String,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let sid = session_id.clone();
        let trust = blocking(move || {
            let session = store.get_session(&sid)?;
            Ok(WorkspaceTrust::evaluate(&store, &session.workspace_root))
        })
        .await?;
        let extensions = match &self.extensions {
            Some(extensions) if extensions.offers(&trust, &server) => Arc::clone(extensions),
            _ => {
                return Ok(CommandOutcome::Rejected {
                    reason: format!("no MCP server '{server}' is available in this workspace"),
                });
            }
        };
        let shared = self.shared();
        let sid = session_id.clone();
        tokio::spawn(async move {
            let message = match extensions.restart(&trust, &server).await {
                Ok(()) => "restarted".to_string(),
                Err(reason) => reason,
            };
            // Trust may have ended while the server was starting.
            shared.withdraw_if_trust_ended(&trust).await;
            shared
                .emit(
                    &sid,
                    ServerEvent::ExtensionNotice {
                        source: server,
                        message,
                    },
                )
                .await;
        });
        Ok(CommandOutcome::Accepted {
            session_id: Some(session_id),
        })
    }

    /// Runs a trust operation on the workspace root named by `workspace` and
    /// replies with the resulting status.
    async fn with_workspace<F>(
        &self,
        workspace: WorkspaceRef,
        op: F,
    ) -> Result<CommandOutcome, CoreError>
    where
        F: FnOnce(&EventStore, &str) -> Result<WorkspaceTrust, String> + Send + 'static,
    {
        let store = Arc::clone(&self.store);
        blocking(move || {
            let root = match workspace {
                WorkspaceRef::Session { session_id } => {
                    store.get_session(&session_id)?.workspace_root
                }
                WorkspaceRef::Path { workspace_root } => workspace_root,
            };
            Ok(match op(&store, &root) {
                Ok(trust) => CommandOutcome::Direct(trust.to_event(true)),
                Err(reason) => CommandOutcome::Rejected { reason },
            })
        })
        .await
    }

    /// Why a chat cannot move to this route. A chat may stay on the provider it has.
    async fn refuse_switch(
        &self,
        session_id: &str,
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> Result<Option<String>, CoreError> {
        let config = self.config();
        let Some(off) = config.off_provider(backend, model, acp_agent) else {
            return Ok(None);
        };
        let store = Arc::clone(&self.store);
        let sid = session_id.to_string();
        let session = blocking(move || store.get_session(&sid)).await?;
        let current = ProviderId::for_route(
            session.active_backend,
            session.model.as_deref(),
            session.acp_agent.as_deref(),
            &config,
        );
        Ok((current.as_ref() != Some(&off)).then(|| off.off_reason()))
    }

    /// The backend that runs as `account`, or why it cannot. Never another account.
    async fn backend_for_account(
        &self,
        backend: Arc<dyn AgentBackend>,
        account: Option<String>,
        workspace_root: &str,
    ) -> Result<Result<Arc<dyn AgentBackend>, String>, CoreError> {
        let config = self.config();
        let store = Arc::clone(&self.store);
        let state_dir = self.state_dir.clone();
        let config_dir = self.config_dir.clone();
        let root = PathBuf::from(workspace_root);
        blocking(move || {
            Ok(account_backend(
                backend,
                account.as_deref(),
                &config,
                &store,
                &state_dir,
                config_dir.as_deref(),
                &root,
            ))
        })
        .await
    }

    /// Why a chat of `kind` in `workspace_root` cannot use the account folder `dir`.
    async fn refuse_account(
        &self,
        kind: BackendKind,
        dir: &str,
        workspace_root: &str,
    ) -> Result<Option<String>, CoreError> {
        let Some(backend) = self.backends.get(kind) else {
            return Ok(Some(format!(
                "{} does not support separate accounts",
                kind.as_str()
            )));
        };
        Ok(self
            .backend_for_account(backend, Some(dir.to_string()), workspace_root)
            .await?
            .err())
    }

    /// Why a task cannot be queued: no provider that is on could ever run it.
    fn refuse_task(
        &self,
        backend: Option<BackendKind>,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> Option<String> {
        let config = self.config();
        if let Some(backend) = backend {
            return config
                .off_provider(backend, model, acp_agent)
                .map(|off| off.off_reason());
        }
        let available = self.backends.kinds();
        let none_left = !config.providers.disabled.is_empty()
            && self.rate_limits.resolve_enabled(
                Some(self.default_backend),
                &available,
                |kind| config.route_enabled(kind, model, acp_agent),
                now_unix_secs(),
            ) == Err(None);
        if !none_left {
            return None;
        }
        let paid_is_on = available.contains(&BackendKind::Native)
            && config.route_enabled(BackendKind::Native, model, acp_agent);
        Some(if paid_is_on {
            "auto tasks do not use the paid API on their own; pass --backend native, \
             or turn another provider on in Settings"
                .to_string()
        } else {
            "no provider that is turned on can run this task; turn one on in Settings".to_string()
        })
    }

    /// Whether a chat may go on with the turned-off provider `off`: it has messages, and
    /// either its route names the provider or its last turn ran there. A native route
    /// without a model follows the settings, so without this a new default would move
    /// the chat onto a provider that is off.
    async fn chat_keeps(
        &self,
        session: &SessionRecord,
        off: &ProviderId,
    ) -> Result<bool, CoreError> {
        let backend = session.active_backend;
        let named = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
        let pinned = match backend {
            BackendKind::Native => named(&session.model),
            BackendKind::Acp => named(&session.acp_agent),
            _ => true,
        };
        let store = Arc::clone(&self.store);
        let sid = session.id.clone();
        let (has_messages, ran_on) = blocking(move || {
            Ok((
                store.has_user_message(&sid)?,
                store.last_turn_provider(&sid, backend)?,
            ))
        })
        .await?;
        let ran_there = matches!(off, ProviderId::Native(provider)
            if ran_on.as_deref() == Some(provider.as_str()));
        Ok(has_messages && (pinned || ran_there))
    }

    /// An ACP route names its agent, so that a chat stays with the one it started on.
    fn named_agent(&self, backend: BackendKind, acp_agent: Option<String>) -> Option<String> {
        if backend != BackendKind::Acp {
            return acp_agent;
        }
        acp_agent
            .filter(|agent| !agent.trim().is_empty())
            .or_else(|| Some(self.config().acp.default_agent.clone()))
    }

    /// Hands an idle session to another agent, with a summary of the conversation so far.
    #[allow(clippy::too_many_arguments)]
    async fn switch_backend(
        &self,
        session_id: String,
        to_backend: BackendKind,
        model: Option<String>,
        acp_agent: Option<String>,
        reasoning_effort: Option<String>,
        reason: Option<String>,
        account: Option<String>,
    ) -> Result<CommandOutcome, CoreError> {
        let rejected = |reason: String| {
            Ok(CommandOutcome::Rejected {
                reason: redact_secrets(&reason),
            })
        };
        // Git can take a while, so it runs before any lock is taken.
        let store = Arc::clone(&self.store);
        let sid = session_id.clone();
        let git_binary = self.config().checkpoints.git_binary.clone();
        let (workspace_root, trust, changes) = blocking(move || {
            let root = store.get_session(&sid)?.workspace_root;
            let trust = WorkspaceTrust::evaluate(&store, &root);
            let path = Path::new(&root);
            let changes = find_git(git_binary.as_deref(), path)
                .and_then(|git| diff_stat(&git, path))
                .ok();
            Ok((root, trust, changes))
        })
        .await?;

        if to_backend == BackendKind::Acp {
            let config = self.config();
            let name = acp_agent
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(config.acp.default_agent.as_str());
            if let Err(reason) = self.resolve_acp_agent(name, &trust) {
                return rejected(reason);
            }
        } else if self.backends.get(to_backend).is_none() {
            return rejected(format!(
                "backend '{}' is not registered",
                to_backend.as_str()
            ));
        }
        if let Some(dir) = account.as_deref()
            && let Some(reason) = self
                .refuse_account(to_backend, dir, &workspace_root)
                .await?
        {
            return rejected(reason);
        }

        // No message can be queued, and no rewind can start, until the switch is stored.
        let _enqueue_guard = self.enqueue_lock.lock().await;
        let _workspace = match &self.checkpoints {
            Some(service) => match service.try_begin_turn(&workspace_root) {
                Some(guard) => Some(guard),
                None => {
                    return rejected("this workspace is being rewound; try again".to_string());
                }
            },
            None => None,
        };
        let busy = self
            .session_turns
            .lock()
            .await
            .get(&session_id)
            .is_some_and(|state| Arc::strong_count(&state.busy) > 1);
        if busy {
            return rejected(
                "cannot switch backend while a turn is active; cancel the turn first".to_string(),
            );
        }
        // A background task runs on the default account and stores its CLI thread in the chat.
        if account.is_some() && self.queue.runs_session(&session_id).await {
            return rejected(
                "cannot switch account while a background task runs in this chat; cancel the task \
                 first"
                    .to_string(),
            );
        }

        if let Some(reason) = self
            .refuse_switch(
                &session_id,
                to_backend,
                model.as_deref(),
                acp_agent.as_deref(),
            )
            .await?
        {
            return rejected(reason);
        }

        let _write_guard = self.write_lock.lock().await;
        let store = Arc::clone(&self.store);
        let sid = session_id.clone();
        let events = blocking(move || {
            let session = store.get_session(&sid)?;
            let reason = reason
                .as_deref()
                .map(str::trim)
                .filter(|reason| !reason.is_empty())
                .unwrap_or("manual handoff");
            let summary_md = build_handoff_bundle(
                &session,
                &store.events_since(&sid, 0)?,
                changes.as_deref(),
                reason,
            );
            store.switch_backend(
                &HandoffRecord {
                    id: Uuid::new_v4().to_string(),
                    session_id: sid,
                    from_backend: session.active_backend,
                    to_backend,
                    reason: redact_secrets(reason),
                    summary_md,
                    created_at: now_unix_secs(),
                },
                zeal_protocol::explicit_model(model.as_deref()),
                acp_agent.as_deref(),
                reasoning_effort.as_deref(),
                account.as_deref(),
            )
        })
        .await?;
        for event in events {
            let _ = self.tx.send(event);
        }
        Ok(CommandOutcome::Accepted {
            session_id: Some(session_id),
        })
    }

    fn shared(&self) -> EngineShared {
        EngineShared {
            store: Arc::clone(&self.store),
            write_lock: Arc::clone(&self.write_lock),
            tx: self.tx.clone(),
            broker: Arc::clone(&self.broker),
            pending_permissions: Arc::clone(&self.pending_permissions),
            session_activity: Arc::clone(&self.session_activity),
            child_pid_hook: Arc::clone(&self.child_pid_hook),
            child_pid_exit_hook: Arc::clone(&self.child_pid_exit_hook),
            checkpoints: self.checkpoints.clone(),
            hooks_dir: self.hooks_dir.clone(),
            state_dir: self.state_dir.clone(),
            config: self.config.current(),
            live_config: self.config.clone(),
            rate_limits: Arc::clone(&self.rate_limits),
            lsp: self.lsp.clone(),
            extensions: self.extensions.clone(),
            symbols: self.backends.symbol_indexes(),
            capabilities: Arc::clone(&self.capabilities),
            orchestrator: Arc::clone(&self.orchestrator),
            sandbox_network: Arc::clone(&self.sandbox_network),
            bridge_url: Arc::clone(&self.bridge_url),
            browser: self.browser.clone(),
            sign_in: self.sign_in.clone(),
            settings_change: self.settings_change(),
            browser_turns: Arc::clone(&self.browser_turns),
            live_questions: self.live_questions.clone(),
            queue: Arc::clone(&self.queue),
        }
    }

    /// Stops the work of a session, deletes its conversation, and removes its worktrees
    /// that hold no work of their own. The others keep their record.
    async fn delete_session(&self, session_id: String) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let sid = session_id.clone();
        let session = blocking(move || store.get_session(&sid)).await?;

        // Held to the end, so that no new turn can start.
        let deadline = tokio::time::Instant::now() + DELETE_WAIT;
        let _enqueue_guard = loop {
            self.stop_session_work(&session_id).await;
            let guard = self.enqueue_lock.lock().await;
            if !self.session_works(&session_id).await {
                break guard;
            }
            drop(guard);
            if tokio::time::Instant::now() >= deadline {
                return Ok(CommandOutcome::Rejected {
                    reason: "the session is still stopping; try again".to_string(),
                });
            }
            tokio::time::sleep(DELETE_POLL).await;
        };
        self.session_turns.lock().await.remove(&session_id);
        self.checkout_states.lock().await.remove(&session_id);
        self.review_cache.clear_session(&session_id);
        self.feedback_previews.clear_session(&session_id);
        self.pull_mutations.clear_session(&session_id);
        self.session_activity.remove(&session_id);

        let store = Arc::clone(&self.store);
        let uses = Arc::clone(&self.worktree_uses);
        let git_binary = self.config().checkpoints.git_binary.clone();
        let (mut summaries, removed) = {
            blocking(move || {
                let worktrees = store.list_worktrees(&session_id)?;
                store.delete_session(&session_id)?;
                let mut removed = Vec::new();
                let cleaned = clean_up(
                    &store,
                    &uses,
                    git_binary.as_deref(),
                    &session.workspace_root,
                    worktrees,
                    |_| false,
                    |worktree| removed.push(worktree.to_summary(0)),
                );
                match cleaned {
                    Ok((_, kept)) => {
                        for worktree in kept {
                            warn!(
                                worktree_id = %worktree.worktree_id,
                                reason = %worktree.reason,
                                "kept a worktree of a deleted session"
                            );
                        }
                    }
                    Err(err) => {
                        warn!(error = %err, "kept the worktrees of a deleted session");
                    }
                }
                Ok((store.list_session_summaries()?, removed))
            })
            .await?
        };
        self.session_activity.overlay(&mut summaries);
        let updates = removed
            .into_iter()
            .map(|worktree| ServerEvent::WorktreeStatusChanged { worktree })
            .chain([ServerEvent::SessionList {
                sessions: summaries.clone(),
            }]);
        for event in updates {
            let _ = self.tx.send(EventEnvelope {
                session_id: String::new(),
                seq: 0,
                event,
            });
        }
        Ok(CommandOutcome::Sessions(summaries))
    }

    /// Cancels the running turn, subagents, and background task of a session.
    async fn stop_session_work(&self, session_id: &str) {
        if let Some(state) = self.session_turns.lock().await.get_mut(session_id) {
            state.stop();
        }
        self.orchestrator.cancel_children(session_id);
        self.queue.cancel_by_session(session_id).await;
    }

    /// Whether a turn or background task of a session is queued, running, or stopping.
    async fn session_works(&self, session_id: &str) -> bool {
        let has_turn = self
            .session_turns
            .lock()
            .await
            .get(session_id)
            .is_some_and(|state| Arc::strong_count(&state.busy) > 1);
        has_turn || self.queue.runs_session(session_id).await
    }

    /// Closes the turns that an earlier daemon process left running when it died.
    ///
    /// Only the daemon may call this, at startup. Another process that shares the
    /// database cannot tell a dead turn from one the daemon is still running.
    async fn reconcile_interrupted_sessions(&self) {
        let store = Arc::clone(&self.store);
        match blocking(move || store.sessions_with_unfinished_turns()).await {
            Ok(sessions) => {
                for session_id in sessions {
                    self.reconcile_interrupted_turn(&session_id).await;
                }
            }
            Err(err) => warn!(error = %err, "failed to look for interrupted turns"),
        }
    }

    /// Closes the unfinished turn of one session, unless this process is running it.
    async fn reconcile_interrupted_turn(&self, session_id: &str) {
        if self.session_works(session_id).await {
            return;
        }
        let _guard = self.write_lock.lock().await;
        if self.session_works(session_id).await {
            return;
        }
        let store = Arc::clone(&self.store);
        let sid = session_id.to_string();
        let Ok(events) = blocking(move || store.events_since(&sid, 0)).await else {
            return;
        };
        let Some(summary) = reconcile_interrupted_summary(&events) else {
            return;
        };
        let mut closing = Vec::new();
        let mut interrupted = Vec::new();
        if let Some(orphan) = inspect_orphaned_turn(&events) {
            // Nothing waits for these answers any more.
            closing.extend(
                orphan
                    .unresolved_permission_ids
                    .into_iter()
                    .map(|request_id| ServerEvent::PermissionResolved {
                        request_id,
                        decision: PermissionDecision::Deny,
                        decided_by: "daemon_restarted".to_string(),
                    }),
            );
            interrupted.push(
                ClassifiedFailure::stopped(
                    TurnFailureKind::DaemonRestarted,
                    "Zeal stopped while this response was in progress.",
                    "Review any changes, then continue from where it stopped or retry.",
                )
                .into_event(
                    orphan.turn_seq,
                    orphan.has_partial_output,
                    orphan.effects,
                ),
            );
            interrupted.extend(orphan.never_run.into_iter().map(|user_seq| {
                ClassifiedFailure::stopped(
                    TurnFailureKind::DaemonRestarted,
                    "Zeal stopped before this message was sent to the agent.",
                    "Retry when you are ready.",
                )
                .into_event(user_seq, false, ToolEffects::default())
            }));
        }
        closing.push(ServerEvent::TurnSummary {
            summary: Box::new(summary),
        });
        closing.extend(interrupted);
        closing.push(ServerEvent::AgentStateChanged {
            state: "idle".to_string(),
        });
        let store_append = Arc::clone(&self.store);
        let sid_append = session_id.to_string();
        if let Ok(envelopes) = blocking(move || {
            closing
                .iter()
                .map(|event| store_append.append_event(&sid_append, None, event))
                .collect::<Result<Vec<_>, _>>()
        })
        .await
        {
            for env in envelopes {
                let _ = self.tx.send(env);
            }
            self.session_activity
                .set_external(session_id, SessionActivity::Interrupted, &self.tx);
        }
    }

    /// Returns the queue of the session, and starts its worker if there is none.
    async fn ensure_session_worker(&self, session_id: &str) -> SessionQueue {
        let mut turns = self.session_turns.lock().await;
        if let Some(existing) = turns.get(session_id) {
            return SessionQueue {
                queue_tx: existing.queue_tx.clone(),
                busy: Arc::clone(&existing.busy),
                user_stop: existing.user_stop.clone(),
            };
        }

        let (queue_tx, mut queue_rx) = mpsc::unbounded_channel::<QueuedWork>();
        let busy = Arc::new(());
        let user_stop = CancellationToken::new();
        turns.insert(
            session_id.to_string(),
            SessionTurnState {
                queue_tx: queue_tx.clone(),
                active_cancel: None,
                user_stop: user_stop.clone(),
                busy: Arc::clone(&busy),
            },
        );
        drop(turns);

        let shared = self.shared();
        let session_turns = Arc::downgrade(&self.session_turns);
        let sid_worker = session_id.to_string();
        let turns_stop = self.turns_stop.clone();

        tokio::spawn(async move {
            while let Some(queued) = queue_rx.recv().await {
                if turns_stop.is_cancelled() {
                    if let QueuedWork::Turn(turn) = queued {
                        report_never_run(
                            &shared,
                            &sid_worker,
                            turn,
                            TurnFailureKind::DaemonRestarted,
                            "Zeal stopped before this message was sent to the agent.",
                        )
                        .await;
                    }
                    continue;
                }
                let shared = shared.for_next_turn();
                let cancel = turns_stop.child_token();
                if let Some(turns_arc) = session_turns.upgrade() {
                    let mut turns = turns_arc.lock().await;
                    if let Some(state) = turns.get_mut(&sid_worker) {
                        state.active_cancel = Some(cancel.clone());
                    }
                }

                // A stop from here on cancels `cancel` too, so none is missed.
                match queued {
                    QueuedWork::Turn(turn) if turn.user_stop.is_cancelled() => {
                        report_never_run(
                            &shared,
                            &sid_worker,
                            turn,
                            TurnFailureKind::Interrupted,
                            "Stopped before this message was sent to the agent.",
                        )
                        .await;
                    }
                    QueuedWork::Turn(turn) => {
                        run_single_turn(&shared, &sid_worker, turn, cancel).await;
                    }
                    QueuedWork::Compact {
                        backend,
                        bound_seq,
                        user_stop,
                        work_guard,
                    } => {
                        if user_stop.is_cancelled() {
                            cancel.cancel();
                        }
                        run_compaction(
                            &shared,
                            &sid_worker,
                            backend,
                            bound_seq,
                            work_guard,
                            cancel,
                        )
                        .await;
                    }
                }

                if let Some(turns_arc) = session_turns.upgrade() {
                    let mut turns = turns_arc.lock().await;
                    if let Some(state) = turns.get_mut(&sid_worker) {
                        state.active_cancel = None;
                    }
                }
            }
        });

        SessionQueue {
            queue_tx,
            busy,
            user_stop,
        }
    }
}

/// The prompt at `turn_seq`, if it is the latest one of the session and its turn ended
/// without completing.
fn retryable_prompt(events: &[EventEnvelope], turn_seq: u64) -> Result<String, String> {
    let latest = events.iter().rev().find_map(|env| match &env.event {
        ServerEvent::UserMessage { content } => Some((env.seq, content)),
        _ => None,
    });
    let Some((_, content)) = latest.filter(|(seq, _)| *seq == turn_seq) else {
        return Err("only the latest message can be retried".to_string());
    };
    let interrupted = events
        .iter()
        .rev()
        .find_map(|env| match &env.event {
            ServerEvent::TurnInterrupted { turn_seq: seq, .. } if *seq == turn_seq => Some(true),
            ServerEvent::TurnSummary { summary } if summary.turn_seq == turn_seq => {
                Some(summary.outcome != TurnOutcome::Completed)
            }
            _ => None,
        })
        .unwrap_or(false);
    if !interrupted {
        return Err("this message was already answered".to_string());
    }
    if is_address_findings_prompt(content) {
        return Err("send the findings to the agent again from the review".to_string());
    }
    Ok(content.clone())
}

/// Closes a turn that waited and will not run.
async fn report_never_run(
    shared: &EngineShared,
    session_id: &str,
    turn: QueuedTurn,
    kind: TurnFailureKind,
    reason: &str,
) {
    let event = ClassifiedFailure::stopped(kind, reason, "Retry when you are ready.").into_event(
        turn.user_seq,
        false,
        ToolEffects::default(),
    );
    shared.emit(session_id, event).await;
    drop(turn.work_guard);
    shared
        .emit(
            session_id,
            ServerEvent::AgentStateChanged {
                state: "idle".to_string(),
            },
        )
        .await;
    let next = match kind {
        TurnFailureKind::DaemonRestarted => SessionActivity::Interrupted,
        TurnFailureKind::Auth | TurnFailureKind::RateLimit | TurnFailureKind::Other => {
            SessionActivity::Failed
        }
        TurnFailureKind::Interrupted => SessionActivity::Idle,
    };
    shared
        .session_activity
        .set_external(session_id, next, &shared.tx);
}

fn resolve_ledger_model(
    backend: BackendKind,
    session_model: Option<&str>,
    default_llm_model: &str,
) -> (Option<String>, Option<String>) {
    if backend == BackendKind::Native {
        let raw = session_model
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_llm_model);
        let (kind, model) = parse_provider_and_model(raw);
        (Some(kind.as_str().to_string()), Some(model))
    } else {
        let model = session_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        (None, model)
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_turn_usage(
    store: &Arc<EventStore>,
    session_id: &str,
    backend: BackendKind,
    provider: Option<String>,
    model: Option<String>,
    usage: TurnUsage,
    turn_count: u32,
    incomplete: bool,
) {
    let store = Arc::clone(store);
    let sid = session_id.to_string();
    let res = blocking(move || {
        store.record_usage(&LedgerEntry {
            session_id: &sid,
            backend,
            provider: provider.as_deref(),
            model: model.as_deref(),
            usage: &usage,
            turn_count,
            incomplete,
        })
    })
    .await;
    if let Err(err) = res {
        warn!(session_id, error = %err, "failed to record usage ledger entry");
    }
}

async fn run_compaction(
    shared: &EngineShared,
    sid: &str,
    backend: Arc<dyn AgentBackend>,
    bound_seq: u64,
    work_guard: WorkGuard,
    cancel: CancellationToken,
) {
    let mut running_guard = RunningTurnGuard::enter(&shared.session_activity, &shared.tx, sid);
    let store = Arc::clone(&shared.store);
    let sid_owned = sid.to_string();
    let session = match blocking(move || store.get_session(&sid_owned)).await {
        Ok(session) => session,
        Err(err) => {
            if !cancel.is_cancelled() {
                shared
                    .emit(
                        sid,
                        ServerEvent::ContextCompactionFailed {
                            reason: redact_secrets(&err.to_string()),
                        },
                    )
                    .await;
            }
            drop(work_guard);
            running_guard.final_activity = Some(SessionActivity::Failed);
            drop(running_guard);
            shared
                .emit(
                    sid,
                    ServerEvent::AgentStateChanged {
                        state: "idle".to_string(),
                    },
                )
                .await;
            return;
        }
    };

    shared
        .emit(
            sid,
            ServerEvent::AgentStateChanged {
                state: "compacting".to_string(),
            },
        )
        .await;

    let (ev_tx, mut ev_rx) = mpsc::channel::<BackendEvent>(TURN_EVENT_CAPACITY);
    let forward = shared.clone();
    let forward_sid = sid.to_string();
    let forward_backend = backend.kind();
    let forward_cancel = cancel.clone();
    let forward_task = tokio::spawn(async move {
        let mut usage = TurnUsage::default();
        let mut reported = false;
        let mut failed_emitted = false;
        while let Some(ev) = ev_rx.recv().await {
            match ev {
                BackendEvent::UsageUpdated {
                    input_tokens,
                    cached_tokens,
                    output_tokens,
                    cost_micros,
                    context_window_tokens,
                } => {
                    usage.add(input_tokens, cached_tokens, output_tokens, cost_micros);
                    reported = true;
                    let has_values = [
                        input_tokens,
                        cached_tokens,
                        output_tokens,
                        cost_micros,
                        context_window_tokens,
                    ]
                    .iter()
                    .any(Option::is_some);
                    if has_values {
                        forward
                            .emit(
                                &forward_sid,
                                ServerEvent::UsageUpdated {
                                    input_tokens,
                                    cached_tokens,
                                    output_tokens,
                                    cost_micros,
                                    context_window_tokens,
                                },
                            )
                            .await;
                    }
                }
                BackendEvent::ContextCompacted {
                    summary,
                    through_seq,
                    tokens_before,
                    tokens_after,
                    automatic,
                } => {
                    if !forward_cancel.is_cancelled() {
                        forward
                            .emit(
                                &forward_sid,
                                ServerEvent::ContextCompacted {
                                    summary: redact_secrets(&summary),
                                    through_seq,
                                    tokens_before,
                                    tokens_after,
                                    automatic,
                                },
                            )
                            .await;
                    }
                }
                BackendEvent::ContextCompactionFailed { reason } => {
                    if !forward_cancel.is_cancelled() {
                        failed_emitted = true;
                        forward
                            .emit(
                                &forward_sid,
                                ServerEvent::ContextCompactionFailed {
                                    reason: redact_secrets(&reason),
                                },
                            )
                            .await;
                    }
                }
                BackendEvent::RateLimitHit {
                    reset_at_unix,
                    message,
                } => {
                    forward
                        .report_rate_limit(
                            &forward_sid,
                            forward_backend,
                            None,
                            reset_at_unix,
                            &message,
                        )
                        .await;
                }
                _ => {}
            }
        }
        (usage, reported, failed_emitted)
    });

    let request = BackendTurnRequest {
        session_id: sid.to_string(),
        workspace_root: PathBuf::from(&session.workspace_root),
        prompt: String::new(),
        external_session_id: session.external_session_id,
        model: session.model.clone(),
        effort: match shared.sign_in.as_ref() {
            Some(sign_in) => sign_in.supported_effort(
                backend.kind(),
                session.account.as_deref(),
                session.model.as_deref(),
                session.reasoning_effort.clone(),
            ),
            None => session.reasoning_effort.clone(),
        },
        project_config_trusted: false,
        after_tool: None,
        protected_globs: Vec::new(),
        turn_seq: bound_seq,
        allow_auto_compact: false,
        external_tools: None,
        attachments: Vec::new(),
        // Only the model provider is called.
        sandbox_policy: None,
        bridge_endpoint: None,
    };

    let result = async {
        let _cli = shared
            .queue
            .deps
            .backends
            .use_cli(backend.kind(), &cancel)
            .await?;
        backend.compact(request, ev_tx, cancel.clone()).await
    }
    .await;
    let (usage, reported, failed_emitted) = forward_task
        .await
        .unwrap_or_else(|_| (TurnUsage::default(), false, false));

    let cancelled = matches!(result, Err(AgentError::Cancelled)) || cancel.is_cancelled();
    let failed = if cancelled {
        false
    } else {
        match result {
            Ok(()) => failed_emitted,
            Err(err) => {
                if !failed_emitted {
                    shared
                        .emit(
                            sid,
                            ServerEvent::ContextCompactionFailed {
                                reason: redact_secrets(&err.to_string()),
                            },
                        )
                        .await;
                }
                true
            }
        }
    };

    if reported {
        let (provider, model) = resolve_ledger_model(
            backend.kind(),
            session.model.as_deref(),
            &shared.config.llm.default_model,
        );
        let incomplete = cancelled || failed || usage.has_gaps();
        record_turn_usage(
            &shared.store,
            sid,
            backend.kind(),
            provider,
            model,
            usage,
            0,
            incomplete,
        )
        .await;
    }

    drop(work_guard);
    let store_act = Arc::clone(&shared.store);
    let sid_act = sid.to_string();
    running_guard.final_activity = Some(
        blocking(move || store_act.latest_session_turn_activity(&sid_act))
            .await
            .unwrap_or(SessionActivity::Idle),
    );
    drop(running_guard);
    shared
        .emit(
            sid,
            ServerEvent::AgentStateChanged {
                state: "idle".to_string(),
            },
        )
        .await;
}

/// Whether `dir`, inside a worktree of `session`, is still the folder the turn was queued for.
fn check_queued_worktree(
    store: &EventStore,
    session: &SessionRecord,
    dir: &Path,
) -> Result<(), CoreError> {
    let worktree = store
        .list_worktrees(&session.id)?
        .into_iter()
        .find(|worktree| dir.starts_with(&worktree.path))
        .filter(|_| dir.is_dir())
        .ok_or_else(|| {
            CoreError::InvalidData(
                "active worktree directory no longer exists; refusing to fall back to the \
                 original checkout"
                    .to_string(),
            )
        })?;
    verify_worktree_path(
        Path::new(&worktree.path),
        Path::new(&session.workspace_root),
    )
    .map_err(CoreError::InvalidData)?;
    if leads_through_link(dir) {
        return Err(CoreError::InvalidData(format!(
            "{} leads through a link; refusing to use it",
            dir.display()
        )));
    }
    Ok(())
}

async fn run_single_turn(
    shared: &EngineShared,
    sid_task: &str,
    mut queued: QueuedTurn,
    cancel: CancellationToken,
) {
    let started = Instant::now();
    let mut running_guard = RunningTurnGuard::enter(&shared.session_activity, &shared.tx, sid_task);
    let store = Arc::clone(&shared.store);
    let sid = sid_task.to_string();
    let hooks_dir = shared.hooks_dir.clone();
    let backend_kind = queued.backend.kind();
    let work_dir = queued.work_dir_override.clone();
    let loaded = blocking(move || {
        let session = match store.get_session(&sid) {
            Ok(session) => session,
            Err(err) => return Ok(Err((None, err))),
        };
        // Checked again, because it may have changed while the turn waited.
        if let Some(dir) = &work_dir
            && let Err(err) = check_queued_worktree(&store, &session, dir)
        {
            return Ok(Err((Some(session), err)));
        }
        let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
        let latest_globs = match store.latest_workspace_protected_globs(&session.workspace_root) {
            Ok(globs) => globs,
            Err(err) => return Ok(Err((Some(session), err))),
        };
        let mut hooks = match hooks_dir {
            Some(dir) => match HookSet::load_global(&dir) {
                Ok(h) => h,
                Err(err) => return Ok(Err((Some(session), CoreError::InvalidData(err)))),
            },
            None => HookSet::default(),
        };
        hooks.extend(trust.policy.hooks.clone());
        Ok(Ok((session, trust, latest_globs, hooks)))
    })
    .await;
    // The account may also have been removed or become unsafe while the turn waited.
    let loaded = match loaded {
        Ok(Ok(loaded)) => match shared
            .orchestrator
            .account_backend(
                Arc::clone(&queued.backend),
                loaded.0.account.clone(),
                Path::new(&loaded.0.workspace_root),
            )
            .await
        {
            Ok(backend) => {
                queued.backend = backend;
                Ok(Ok(loaded))
            }
            Err(err) => Ok(Err((Some(loaded.0), err))),
        },
        other => other,
    };
    let (latest, trust, latest_globs, hooks) = match loaded {
        Ok(Ok(loaded)) => loaded,
        Ok(Err((maybe_session, err))) => {
            let (provider, model) = resolve_ledger_model(
                backend_kind,
                maybe_session.as_ref().and_then(|s| s.model.as_deref()),
                &shared.config.llm.default_model,
            );
            record_turn_usage(
                &shared.store,
                sid_task,
                backend_kind,
                provider,
                model,
                TurnUsage::default(),
                1,
                true,
            )
            .await;
            let err_msg = redact_secrets(&err.to_string());
            shared
                .emit(
                    sid_task,
                    ServerEvent::Error {
                        message: err_msg.clone(),
                    },
                )
                .await;
            shared
                .emit(
                    sid_task,
                    ServerEvent::TurnSummary {
                        summary: Box::new(TurnSummary {
                            turn_seq: queued.user_seq,
                            outcome: TurnOutcome::Failed,
                            reason: Some(err_msg),
                            elapsed_ms: Some(0),
                            usage: TurnUsageSummary {
                                incomplete: true,
                                ..TurnUsageSummary::default()
                            },
                            mutating_tool_calls: 0,
                            changes: TurnChangesSummary::empty_turn_delta(),
                            checks: Vec::new(),
                            checkpoint_id: None,
                            pre_shell_checkpoint_ids: Vec::new(),
                            checkpoint_failed: None,
                            pull_requests: Vec::new(),
                            models: Vec::new(),
                        }),
                    },
                )
                .await;
            let failure = classify_turn_failure(backend_kind, &err.to_string(), None, false);
            shared
                .emit(
                    sid_task,
                    failure.into_event(queued.user_seq, false, ToolEffects::default()),
                )
                .await;
            drop(queued.work_guard);
            running_guard.final_activity = Some(SessionActivity::Failed);
            drop(running_guard);
            shared
                .emit(
                    sid_task,
                    ServerEvent::AgentStateChanged {
                        state: "idle".to_string(),
                    },
                )
                .await;
            return;
        }
        Err(err) => {
            let (provider, model) =
                resolve_ledger_model(backend_kind, None, &shared.config.llm.default_model);
            record_turn_usage(
                &shared.store,
                sid_task,
                backend_kind,
                provider,
                model,
                TurnUsage::default(),
                1,
                true,
            )
            .await;
            let err_msg = redact_secrets(&err.to_string());
            shared
                .emit(
                    sid_task,
                    ServerEvent::Error {
                        message: err_msg.clone(),
                    },
                )
                .await;
            shared
                .emit(
                    sid_task,
                    ServerEvent::TurnSummary {
                        summary: Box::new(TurnSummary {
                            turn_seq: queued.user_seq,
                            outcome: TurnOutcome::Failed,
                            reason: Some(err_msg),
                            elapsed_ms: Some(0),
                            usage: TurnUsageSummary {
                                incomplete: true,
                                ..TurnUsageSummary::default()
                            },
                            mutating_tool_calls: 0,
                            changes: TurnChangesSummary::empty_turn_delta(),
                            checks: Vec::new(),
                            checkpoint_id: None,
                            pre_shell_checkpoint_ids: Vec::new(),
                            checkpoint_failed: None,
                            pull_requests: Vec::new(),
                            models: Vec::new(),
                        }),
                    },
                )
                .await;
            let failure = classify_turn_failure(backend_kind, &err.to_string(), None, false);
            shared
                .emit(
                    sid_task,
                    failure.into_event(queued.user_seq, false, ToolEffects::default()),
                )
                .await;
            drop(queued.work_guard);
            running_guard.final_activity = Some(SessionActivity::Failed);
            drop(running_guard);
            shared
                .emit(
                    sid_task,
                    ServerEvent::AgentStateChanged {
                        state: "idle".to_string(),
                    },
                )
                .await;
            return;
        }
    };

    shared
        .emit(
            sid_task,
            ServerEvent::AgentStateChanged {
                state: "streaming".to_string(),
            },
        )
        .await;
    if trust.state.is_restricted() {
        shared.emit(sid_task, trust.to_event(false)).await;
    }

    let spawned_pids: Arc<std::sync::Mutex<Vec<u32>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let on_spawn: ChildPidCallback = {
        let outer = shared.child_pid_hook.lock().ok().and_then(|s| s.clone());
        let recorded = Arc::clone(&spawned_pids);
        Arc::new(move |pid| {
            if let Ok(mut list) = recorded.lock() {
                list.push(pid);
            }
            if let Some(ref hook) = outer {
                hook(pid);
            }
        })
    };

    let session_workspace_root = PathBuf::from(&latest.workspace_root);
    let has_work_dir_override = queued.work_dir_override.is_some();
    let workspace_root = queued
        .work_dir_override
        .unwrap_or_else(|| session_workspace_root.clone());
    let initial_worktree_sha256 = if has_work_dir_override {
        let store = Arc::clone(&shared.store);
        let root = workspace_root.to_string_lossy().into_owned();
        blocking(move || Ok(WorkspaceTrust::evaluate(&store, &root).bundle_sha256))
            .await
            .unwrap_or_default()
    } else {
        None
    };
    let session_model = latest.model.clone();
    let protected_globs = workspace_globs(&shared.broker, &trust, latest_globs);

    if let Some(lsp) = &shared.lsp {
        if trust.state.is_restricted() {
            lsp.configure(&session_workspace_root, None);
        } else if backend_kind == BackendKind::Native {
            lsp.configure(
                &session_workspace_root,
                workspace_servers(&shared.config.lsp, &trust, &protected_globs),
            );
        }
    }
    // External agents can change project settings without asking, so no server may
    // load the project during their turn.
    let lsp_pause = match &shared.lsp {
        Some(lsp) if backend_kind != BackendKind::Native => {
            Some(lsp.pause(&session_workspace_root).await)
        }
        _ => None,
    };

    let requested_model = zeal_protocol::explicit_model(session_model.as_deref())
        .map(ToString::to_string)
        .or_else(|| {
            (backend_kind == BackendKind::Native)
                .then(|| {
                    zeal_protocol::explicit_model(Some(&shared.config.llm.default_model))
                        .map(ToString::to_string)
                })
                .flatten()
        });

    let scope = Arc::new(TurnScope {
        session_id: sid_task.to_string(),
        account: latest.account.clone(),
        workspace_root: workspace_root.clone(),
        session_root: session_workspace_root.clone(),
        backend: backend_kind,
        backend_name: backend_kind.as_str().to_string(),
        requested_model,
        autonomy_mode: cap_autonomy_for_caller(latest.autonomy_mode, queued.allow_privileged),
        protected_globs,
        policy: trust.policy.clone(),
        initial_bundle_sha256: trust.bundle_sha256.clone(),
        initial_worktree_sha256,
        hooks,
        post_edit_failures: Mutex::new(BTreeMap::new()),
        on_spawn,
        used_tools: AtomicBool::new(false),
        edited_files: AtomicBool::new(false),
        lsp_notes: Mutex::new(HashSet::new()),
        cancel: cancel.clone(),
        turn_seq: queued.user_seq,
        prompted_commands: Mutex::new(HashSet::new()),
        usage: std::sync::Mutex::new(TurnUsage::default()),
        denied_tools: std::sync::Mutex::new(Vec::new()),
        recorder: std::sync::Mutex::new(TurnRecorder::new(queued.user_seq)),
        has_partial_output: AtomicBool::new(false),
        rate_limit: std::sync::Mutex::new(None),
        timings: std::sync::Mutex::new(TurnTimings {
            received: queued.received_at,
            started,
            checkpointed: None,
            backend_started: None,
            first_event: None,
            first_text: None,
        }),
    });

    changes::capture_checkout_baseline_if_absent(shared, &scope, has_work_dir_override).await;

    let mut turn_start_snapshot: Option<Snapshot> = None;
    if let Some(service) = shared.checkpoints() {
        let request = scope.checkpoint(CheckpointKind::Turn, one_line(&queued.content));
        match shared.take_checkpoint(service, request).await {
            Ok((snapshot, record)) => {
                turn_start_snapshot = Some(snapshot);
                if let Some(rec) = record
                    && let Ok(mut recorder) = scope.recorder.lock()
                {
                    recorder.record_turn_checkpoint(rec.id);
                }
            }
            Err(reason) => {
                let redacted = redact_secrets(&reason);
                if let Ok(mut recorder) = scope.recorder.lock() {
                    recorder.record_turn_checkpoint_failed(redacted.clone());
                }
                // Losing the ability to rewind must not stop the user from working.
                shared
                    .emit(
                        sid_task,
                        ServerEvent::CheckpointFailed {
                            kind: CheckpointKind::Turn,
                            reason: redacted,
                        },
                    )
                    .await;
            }
        }
    }
    scope.mark(|t| t.checkpointed = Some(Instant::now()));

    let cleanup_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    // `call_browser_tool` asks and audits these itself, so the generic path must not.
    let browser_offered = scope.is_native()
        && shared
            .browser
            .as_ref()
            .is_some_and(|browser| browser.unavailable().is_none());
    let on_permission: PermissionCallback = {
        let shared = shared.clone();
        let scope = Arc::clone(&scope);
        let cleanup_tasks = Arc::clone(&cleanup_tasks);
        let cancel = cancel.clone();
        Arc::new(move |query: BackendPermissionQuery| {
            let shared = shared.clone();
            let scope = Arc::clone(&scope);
            let cleanup_tasks = Arc::clone(&cleanup_tasks);
            let cancel = cancel.clone();
            Box::pin(async move {
                if browser_offered && browser::is_browser_tool(&query.tool_name) {
                    return BackendPermissionReply::Allow {
                        updated_input: Some(query.input),
                    };
                }
                let tool_name = query.tool_name.clone();
                let original_input = query.input.clone();
                let reply = evaluate_and_await_permission(
                    shared.clone(),
                    Arc::clone(&scope),
                    cleanup_tasks,
                    query,
                    cancel,
                )
                .await;
                if let BackendPermissionReply::Allow { ref updated_input } = reply {
                    let effective_input = updated_input.as_ref().unwrap_or(&original_input);
                    let (action, paths, _) = scope.classify(&tool_name, effective_input);
                    if action == ToolActionKind::Edit {
                        shared.lsp_before_tool(&scope, action, &paths).await;
                    }
                }
                reply
            })
        })
    };

    let external_tools = shared.turn_tools(&scope, &trust).await;

    let events = {
        let store = Arc::clone(&shared.store);
        let sid = sid_task.to_string();
        let turn_seq = queued.user_seq;
        let rewind = latest.rewind_seed_pending && backend_kind != BackendKind::Native;
        blocking(move || {
            if rewind || store.pending_promotion(&sid, turn_seq)? {
                store.events_since(&sid, 0)
            } else {
                Ok(Vec::new())
            }
        })
        .await
        .unwrap_or_else(|err| {
            warn!(error = %err, "failed to load the conversation at the start of a turn");
            Vec::new()
        })
    };
    let mut attachments = promoted_blocks(&events, queued.user_seq);
    if queued.resolve_mentions {
        let place = MentionPlace {
            root: &workspace_root,
            protected_globs: &scope.protected_globs,
            cancel: &cancel,
        };
        let allowed = MentionUse::Turn {
            scope: &scope,
            trust: &trust,
        };
        let blocks = shared
            .attach_mentions(sid_task, &queued.content, place, allowed)
            .await;
        attachments.extend(blocks);
    }

    let mut prompt = queued.content;
    // The native agent rebuilds its history from the store, so only external CLIs lose the
    // conversation when their session is replaced by a handoff or a rewind.
    let is_external = matches!(
        backend_kind,
        BackendKind::Claude | BackendKind::Codex | BackendKind::Acp
    );
    let handoff_seed = latest.handoff_seed_md.filter(|_| is_external);
    let used_handoff_seed = handoff_seed.is_some();
    if let Some(summary) = handoff_seed {
        // The text ends where Zeal says so, and none of it is a mention that the user typed.
        let summary = summary.replace("</handoff>", "< /handoff>");
        let summary = without_mentions(&summary);
        prompt = format!("<handoff>\n{summary}\n</handoff>\n\n{prompt}");
    } else if latest.rewind_seed_pending && is_external {
        prompt = seed_prompt(&events, queued.user_seq, &prompt);
    }
    if backend_kind != BackendKind::Native {
        prompt = prompt_with_blocks(&prompt, &std::mem::take(&mut attachments));
    }

    let after_tool = {
        let shared = shared.clone();
        let scope = Arc::clone(&scope);
        ToolResultCallback(Arc::new(move |tool_name, input| {
            let shared = shared.clone();
            let scope = Arc::clone(&scope);
            Box::pin(async move {
                let (action, paths, _) = scope.classify(&tool_name, &input);
                match action {
                    ToolActionKind::Read => {
                        shared.lsp_after_tool(&scope, action, &paths).await;
                        None
                    }
                    ToolActionKind::Edit => {
                        scope.edited_files.store(true, Ordering::Relaxed);
                        if let Ok(mut recorder) = scope.recorder.lock() {
                            recorder.record_edit_succeeded();
                        }
                        let hook_note =
                            shared.run_post_edit_hooks(&scope, &tool_name, &input).await;
                        let lsp_note = shared.lsp_after_tool(&scope, action, &paths).await;
                        match (hook_note, lsp_note) {
                            (Some(h), Some(l)) => Some(format!("{h}\n\n{l}")),
                            (Some(h), None) => Some(h),
                            (None, Some(l)) => Some(l),
                            (None, None) => None,
                        }
                    }
                    _ => None,
                }
            })
        }))
    };

    // Servers and mentions can take a while, and skills are read only after this.
    let project_config_trusted =
        !trust.state.is_restricted() && shared.trust_still_holds(&trust).await;
    if !project_config_trusted && external_tools.is_some() {
        shared.withdraw_if_trust_ended(&trust).await;
    }

    let mut sandbox_policy = build_turn_sandbox_policy(
        &shared.config.sandbox,
        backend_kind,
        &workspace_root,
        &shared.state_dir,
        sid_task,
    );
    apply_account(
        &mut sandbox_policy,
        &shared.config.accounts,
        scope.account.as_deref(),
    );
    let turn_bridge_url = shared.sandbox_network.apply_for_agent(
        &shared.config.sandbox,
        shared.bridge_url.get().cloned(),
        &mut sandbox_policy,
    );
    let enabled_plugins_for_turn: HashSet<String> = shared
        .extensions
        .as_ref()
        .map(|e| e.enabled_plugin_ids())
        .unwrap_or_default();
    let effective_mode_for_turn = trust.policy.overlay.clamp(scope.autonomy_mode);
    let trusted_mcp_tools = external_tools.filter(|_| project_config_trusted);
    let final_external_tools = if backend_kind == BackendKind::Native {
        let mut root_cap = root_capability_for_turn(
            sid_task,
            &session_workspace_root,
            effective_mode_for_turn,
            enabled_plugins_for_turn.clone(),
        );
        if has_work_dir_override {
            root_cap.worktree_path = Some(workspace_root.clone());
        }
        let tools = SpawnAgentToolSet::wrap(
            trusted_mcp_tools,
            Arc::clone(&shared.orchestrator),
            root_cap,
            shared.bridge_url.get().cloned(),
        );
        Some(if browser_offered {
            BrowserToolSet::wrap(
                tools,
                shared.clone(),
                Arc::clone(&scope),
                session_workspace_root.clone(),
            )
        } else {
            tools
        })
    } else {
        trusted_mcp_tools
    };
    struct RootBridgeTokenGuard {
        registry: Arc<CapabilityRegistry>,
        turns: BrowserTurns,
        agent_id: String,
    }
    impl Drop for RootBridgeTokenGuard {
        fn drop(&mut self) {
            self.registry.revoke(&self.agent_id);
            self.turns
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.agent_id);
        }
    }
    let (bridge_endpoint, _root_bridge_guard) = if is_external && let Some(url) = turn_bridge_url {
        let root_agent_id = format!(
            "root-turn-{sid_task}-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let mut root_cap = root_capability_for_turn(
            sid_task,
            &session_workspace_root,
            effective_mode_for_turn,
            enabled_plugins_for_turn,
        );
        if has_work_dir_override {
            root_cap.worktree_path = Some(workspace_root.clone());
        }
        root_cap.agent_id = root_agent_id.clone();
        let token = shared.capabilities.issue(root_cap);
        shared
            .browser_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(root_agent_id.clone(), Arc::clone(&scope));
        (
            Some(zeal_agents::BridgeEndpointConfig {
                url,
                bearer_token: token.as_str().to_string(),
            }),
            Some(RootBridgeTokenGuard {
                registry: Arc::clone(&shared.capabilities),
                turns: Arc::clone(&shared.browser_turns),
                agent_id: root_agent_id,
            }),
        )
    } else {
        (None, None)
    };
    let effort = match shared.sign_in.as_ref() {
        Some(sign_in) => sign_in.supported_effort(
            backend_kind,
            scope.account.as_deref(),
            latest.model.as_deref(),
            latest.reasoning_effort,
        ),
        None => latest.reasoning_effort,
    };
    let resumed = latest.external_session_id.is_some();
    let request = BackendTurnRequest {
        session_id: sid_task.to_string(),
        workspace_root,
        prompt,
        external_session_id: latest.external_session_id,
        model: latest.model,
        effort,
        project_config_trusted,
        after_tool: Some(after_tool),
        sandbox_policy: Some(sandbox_policy),
        protected_globs: scope.protected_globs.clone(),
        turn_seq: scope.turn_seq,
        allow_auto_compact: true,
        external_tools: final_external_tools,
        attachments,
        bridge_endpoint,
    };

    if matches!(
        backend_kind,
        BackendKind::Claude | BackendKind::Codex | BackendKind::Acp
    ) {
        shared
            .emit(
                sid_task,
                ServerEvent::ContextTainted {
                    source: backend_kind.as_str().to_string(),
                },
            )
            .await;
    }

    let end = if cancel.is_cancelled() {
        TurnEnd::Cancelled
    } else {
        scope.mark(|t| {
            t.backend_started.get_or_insert_with(Instant::now);
        });
        run_until_verified(shared, &scope, &queued.backend, request, on_permission).await
    };
    scope.log_timings(
        resumed,
        match &end {
            TurnEnd::Completed => "completed",
            TurnEnd::Cancelled => "cancelled",
            TurnEnd::Failed(_) => "failed",
        },
    );

    // Ensure any dropped permission cleanup tasks complete before reporting `idle`.
    let pending_cleanups = cleanup_tasks
        .lock()
        .map(|mut v| std::mem::take(&mut *v))
        .unwrap_or_default();
    for task in pending_cleanups {
        let _ = task.await;
    }

    // Unregister every spawned PID now that the backend turn has exited (avoid PID reuse lockouts).
    if let Some(exit_hook) = shared
        .child_pid_exit_hook
        .lock()
        .ok()
        .and_then(|s| s.clone())
        && let Ok(pids) = spawned_pids.lock()
    {
        for pid in pids.iter().copied() {
            exit_hook(pid);
        }
    }

    let reported_ledger_model = if backend_kind == BackendKind::Native {
        None
    } else {
        scope
            .recorder
            .lock()
            .ok()
            .and_then(|rec| rec.last_reported_model())
    };
    let (ledger_provider, ledger_model) = resolve_ledger_model(
        backend_kind,
        reported_ledger_model
            .as_deref()
            .or(session_model.as_deref()),
        &shared.config.llm.default_model,
    );
    let turn_usage = scope.usage.lock().map(|u| u.clone()).unwrap_or_default();
    let incomplete = !matches!(end, TurnEnd::Completed) || turn_usage.has_gaps();
    record_turn_usage(
        &shared.store,
        sid_task,
        backend_kind,
        ledger_provider,
        ledger_model,
        turn_usage.clone(),
        1,
        incomplete,
    )
    .await;

    let (outcome, outcome_reason) = match &end {
        TurnEnd::Completed => (TurnOutcome::Completed, None),
        TurnEnd::Failed(message) => (TurnOutcome::Failed, Some(redact_secrets(message))),
        TurnEnd::Cancelled => {
            if queued.user_stop.is_cancelled() {
                (TurnOutcome::Cancelled, None)
            } else {
                (
                    TurnOutcome::Interrupted,
                    Some("Daemon stopped while turn was running".to_string()),
                )
            }
        }
    };

    let (had_any_tool_call, mutating_tool_calls) = scope
        .recorder
        .lock()
        .map(|r| (r.had_any_tool_call(), r.mutating_tool_calls()))
        .unwrap_or((false, 0));

    let turn_changes = if !had_any_tool_call {
        TurnChangesSummary::empty_turn_delta()
    } else if outcome == TurnOutcome::Interrupted {
        match tokio::time::timeout(
            Duration::from_millis(500),
            changes::compute_turn_changes_summary(
                shared,
                &scope,
                turn_start_snapshot,
                mutating_tool_calls,
                has_work_dir_override,
            ),
        )
        .await
        {
            Ok(summary) => summary,
            Err(_) => {
                TurnChangesSummary::unavailable("Timed out computing changes during shutdown")
            }
        }
    } else {
        changes::compute_turn_changes_summary(
            shared,
            &scope,
            turn_start_snapshot,
            mutating_tool_calls,
            has_work_dir_override,
        )
        .await
    };

    // A turn that only read files stays lightweight, even in a session with a linked PR.
    let linked_prs: Vec<TurnPullRequestRef> = if mutating_tool_calls > 0 {
        let store = Arc::clone(&shared.store);
        let sid = sid_task.to_string();
        blocking(move || store.list_session_pull_links(&sid))
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|link| TurnPullRequestRef {
                owner: link.key.owner,
                repo: link.key.repo,
                number: link.key.number,
                title: None,
                state: None,
                source: TurnPullRequestSource::Linked,
            })
            .collect()
    } else {
        Vec::new()
    };

    let effects = scope
        .recorder
        .lock()
        .map(|r| r.tool_effects())
        .unwrap_or_default();
    let has_partial_output = scope.has_partial_output.load(Ordering::Relaxed);
    let interrupted = match &end {
        TurnEnd::Completed => None,
        TurnEnd::Cancelled => {
            let hint = if has_partial_output || effects.had_side_effects {
                "Continue from where it stopped, or retry."
            } else {
                "Retry when you are ready."
            };
            Some(if outcome == TurnOutcome::Cancelled {
                ClassifiedFailure::stopped(
                    TurnFailureKind::Interrupted,
                    "You stopped this response.",
                    hint,
                )
            } else {
                ClassifiedFailure::stopped(
                    TurnFailureKind::DaemonRestarted,
                    "Zeal stopped while this response was in progress.",
                    hint,
                )
            })
        }
        TurnEnd::Failed(message) => {
            let rate_limit = scope.rate_limit.lock().map(|limit| *limit).unwrap_or(None);
            let classified =
                classify_turn_failure(backend_kind, message, rate_limit, has_partial_output);
            if classified.kind == zeal_protocol::TurnFailureKind::Auth
                && let Some(sign_in) = &shared.sign_in
            {
                sign_in.record_auth_failure(
                    backend_kind,
                    scope.account.clone(),
                    shared.settings_change.clone(),
                );
            }
            Some(classified)
        }
    }
    .map(|failure| failure.into_event(scope.turn_seq, has_partial_output, effects));

    let recorder = scope
        .recorder
        .lock()
        .map(|mut r| std::mem::replace(&mut *r, TurnRecorder::new(scope.turn_seq)))
        .unwrap_or_else(|_| TurnRecorder::new(scope.turn_seq));
    let summary = recorder.finalize(
        outcome,
        outcome_reason.clone(),
        &turn_usage,
        incomplete,
        turn_changes,
        linked_prs,
    );

    match end {
        TurnEnd::Completed => {
            if let Some(sign_in) = &shared.sign_in {
                sign_in.record_turn_completed(
                    backend_kind,
                    scope.account.clone(),
                    shared.settings_change.clone(),
                );
            }
            if used_handoff_seed {
                let store = Arc::clone(&shared.store);
                let sid = sid_task.to_string();
                if let Err(err) = blocking(move || store.clear_handoff_seed(&sid)).await {
                    warn!(session_id = sid_task, error = %err, "failed to clear handoff seed");
                }
            }
            shared
                .emit(
                    sid_task,
                    ServerEvent::TurnSummary {
                        summary: Box::new(summary),
                    },
                )
                .await;
            shared.emit(sid_task, ServerEvent::TurnCompleted).await;
            if !shared.queue.is_task_session(sid_task).await {
                shared
                    .queue
                    .notify_turn_completed("Your chat turn finished.");
            }
        }
        TurnEnd::Cancelled => {
            shared
                .emit(
                    sid_task,
                    ServerEvent::TurnSummary {
                        summary: Box::new(summary),
                    },
                )
                .await;
            shared.emit(sid_task, ServerEvent::TurnCancelled).await;
        }
        TurnEnd::Failed(message) => {
            let redacted = redact_secrets(&message);
            shared
                .emit(
                    sid_task,
                    ServerEvent::Error {
                        message: redacted.clone(),
                    },
                )
                .await;
            shared
                .emit(
                    sid_task,
                    ServerEvent::TurnSummary {
                        summary: Box::new(summary),
                    },
                )
                .await;
            if !shared.queue.is_task_session(sid_task).await {
                shared.queue.notify_turn_failed(&redacted);
            }
        }
    }

    if let Some(event) = interrupted {
        shared.emit(sid_task, event).await;
    }

    drop(lsp_pause);
    // Release the workspace first, so a client that sees `idle` can rewind at once.
    drop(queued.work_guard);
    running_guard.final_activity = Some(match outcome {
        TurnOutcome::Completed => SessionActivity::Completed,
        TurnOutcome::Failed => SessionActivity::Failed,
        TurnOutcome::Interrupted => SessionActivity::Interrupted,
        TurnOutcome::Cancelled => SessionActivity::Idle,
    });
    drop(running_guard);
    shared
        .emit(
            sid_task,
            ServerEvent::AgentStateChanged {
                state: "idle".to_string(),
            },
        )
        .await;
}

enum TurnEnd {
    Completed,
    Cancelled,
    Failed(String),
}

/// Runs the backend, then late language server diagnostics (at most once), then
/// the `on_stop` hooks. While a hook fails, its output is sent back to the backend
/// as the next prompt, up to the hook's `max_attempts`.
async fn run_until_verified(
    shared: &EngineShared,
    scope: &Arc<TurnScope>,
    backend: &Arc<dyn AgentBackend>,
    mut request: BackendTurnRequest,
    on_permission: PermissionCallback,
) -> TurnEnd {
    // One counter for all hooks, so alternating failures cannot loop forever.
    let mut failures = 0;
    let mut lsp_feedback_sent = false;
    loop {
        let on_permission = Arc::clone(&on_permission);
        let run_res = run_backend(shared, scope, backend, request.clone(), on_permission).await;
        request.allow_auto_compact = false;
        match run_res {
            Ok(()) => {}
            Err(AgentError::Cancelled) => return TurnEnd::Cancelled,
            Err(_) if scope.cancel.is_cancelled() => return TurnEnd::Cancelled,
            Err(err) => return TurnEnd::Failed(err.to_string()),
        }

        if !lsp_feedback_sent {
            let lsp_feedback = shared.lsp_final_feedback(scope).await;
            if scope.cancel.is_cancelled() {
                return TurnEnd::Cancelled;
            }
            if let Some(feedback) = lsp_feedback {
                lsp_feedback_sent = true;
                if let Ok(mut recorder) = scope.recorder.lock() {
                    recorder.record_lsp_errors();
                }
                shared
                    .emit(
                        &scope.session_id,
                        ServerEvent::VerificationFailed {
                            hook: "language-server".to_string(),
                            attempt: 1,
                            max_attempts: 2,
                            feedback: feedback.clone(),
                        },
                    )
                    .await;
                if let Err(err) =
                    refresh_request_after_gate(shared, scope, &mut request, feedback).await
                {
                    return TurnEnd::Failed(err);
                }
                continue;
            }
        }

        let failed = shared.first_failed_gate(scope).await;
        if scope.cancel.is_cancelled() {
            return TurnEnd::Cancelled;
        }
        let Some((hook, feedback)) = failed else {
            return TurnEnd::Completed;
        };
        failures += 1;
        shared
            .emit(
                &scope.session_id,
                ServerEvent::VerificationFailed {
                    hook: hook.name.clone(),
                    attempt: failures,
                    max_attempts: hook.max_attempts,
                    feedback: feedback.clone(),
                },
            )
            .await;
        if failures >= hook.max_attempts {
            return TurnEnd::Failed(format!(
                "verification hook '{}' still fails after {failures} attempts",
                hook.name
            ));
        }

        if let Err(err) = refresh_request_after_gate(shared, scope, &mut request, feedback).await {
            return TurnEnd::Failed(err);
        }
    }
}

/// Continues with `feedback` in the CLI session the previous run created or resumed, and
/// re-evaluates trust so a CLI cannot run trusted after writing repo config (§4.7).
async fn refresh_request_after_gate(
    shared: &EngineShared,
    scope: &TurnScope,
    request: &mut BackendTurnRequest,
    feedback: String,
) -> Result<(), String> {
    // The output of a program, not text that the user typed.
    request.prompt = if scope.is_native() {
        feedback
    } else {
        without_mentions(&feedback).into_owned()
    };
    let store = Arc::clone(&shared.store);
    let session_id = scope.session_id.clone();
    let session_root = scope.session_root.to_string_lossy().into_owned();
    let worktree = (scope.workspace_root != scope.session_root)
        .then(|| scope.workspace_root.to_string_lossy().into_owned());
    let (ext_id, current_trust, worktree_trust) = blocking(move || {
        let session = store.get_session(&session_id)?;
        let trust = WorkspaceTrust::evaluate(&store, &session_root);
        let worktree_trust = worktree.map(|root| WorkspaceTrust::evaluate(&store, &root));
        Ok((session.external_session_id, trust, worktree_trust))
    })
    .await
    .map_err(|err| err.to_string())?;
    request.external_session_id = ext_id;
    // The worktree itself is never trusted, so only a change of its files counts.
    let worktree_changed = worktree_trust.is_some_and(|trust| {
        trust.state == WorkspaceTrustState::Invalid
            || trust.bundle_sha256 != scope.initial_worktree_sha256
    });
    if current_trust.state.is_restricted()
        || current_trust.bundle_sha256 != scope.initial_bundle_sha256
        || worktree_changed
    {
        request.project_config_trusted = false;
        request.external_tools = None;
        if let Some(extensions) = &shared.extensions {
            extensions.withdraw_project(&scope.session_root).await;
        }
    }
    Ok(())
}

/// Runs the backend once and forwards its events until it has exited.
async fn run_backend(
    shared: &EngineShared,
    scope: &Arc<TurnScope>,
    backend: &Arc<dyn AgentBackend>,
    request: BackendTurnRequest,
    on_permission: PermissionCallback,
) -> Result<(), AgentError> {
    // Held for the whole turn, so that its CLI is not replaced under it.
    let _cli = shared
        .queue
        .deps
        .backends
        .use_cli(backend.kind(), &scope.cancel)
        .await?;
    let (ev_tx, ev_rx) = mpsc::channel::<BackendEvent>(TURN_EVENT_CAPACITY);
    let mut ev_rx = RedactedEvents::new(ev_rx);
    let forward = shared.clone();
    let forward_sid = scope.session_id.clone();
    let forward_backend = backend.kind();
    let forward_scope = Arc::clone(scope);
    let forward_task = tokio::spawn(async move {
        struct InFlightTool {
            tool_name: String,
            target: Option<String>,
            detail: Option<String>,
            started_at: std::time::Instant,
            redactor: zeal_protocol::StreamRedactor,
            sanitizer: zeal_protocol::StreamTerminalSanitizer,
            emitted_inline_bytes: usize,
            retained: String,
            total_bytes: u64,
            truncated_at_capture: bool,
            streamed_any: bool,
            is_browser_bridge: bool,
        }

        fn append_bounded(
            retained: &mut String,
            total_bytes: &mut u64,
            truncated: &mut bool,
            max_retained: usize,
            text: &str,
        ) {
            if text.is_empty() {
                return;
            }
            *total_bytes = total_bytes.saturating_add(text.len() as u64);
            let remaining = max_retained.saturating_sub(retained.len());
            if remaining == 0 {
                *truncated = true;
                return;
            }
            if text.len() <= remaining {
                retained.push_str(text);
            } else {
                let mut end = remaining;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                retained.push_str(&text[..end]);
                *truncated = true;
            }
        }

        fn slice_utf8_prefix(s: &str, max_bytes: usize) -> &str {
            if s.len() <= max_bytes {
                return s;
            }
            let mut end = max_bytes;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            &s[..end]
        }

        let tool_cfg = forward.config.tool_output.clone();
        // Edits in progress, by call ID. The native agent runs its hooks itself.
        let mut edits: HashMap<String, (String, String)> = HashMap::new();
        let mut in_flight: HashMap<String, InFlightTool> = HashMap::new();

        while let Some(ev) = ev_rx.recv().await {
            forward_scope.mark(|t| {
                t.first_event.get_or_insert_with(Instant::now);
            });
            activity::record_event(&forward.store, &forward_sid, forward_backend, &ev).await;
            let emit = async |ev| {
                if let Some(event) = background::client_event(ev) {
                    forward.emit(&forward_sid, event).await;
                }
            };
            match &ev {
                BackendEvent::TokenDelta(_) | BackendEvent::ThinkingDelta(_) => {
                    if matches!(&ev, BackendEvent::TokenDelta(text) if !text.is_empty()) {
                        forward_scope
                            .has_partial_output
                            .store(true, Ordering::Relaxed);
                        forward_scope.mark(|t| {
                            t.first_text.get_or_insert_with(Instant::now);
                        });
                    }
                    if let Ok(mut limit) = forward_scope.rate_limit.lock() {
                        *limit = None;
                    }
                }
                BackendEvent::RateLimitHit { reset_at_unix, .. } => {
                    if let Ok(mut limit) = forward_scope.rate_limit.lock() {
                        *limit = Some(*reset_at_unix);
                    }
                }
                _ => {}
            }
            match ev {
                BackendEvent::ExternalSessionId(ext_id) => {
                    let s = Arc::clone(&forward.store);
                    let sid_c = forward_sid.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        s.update_external_session_id(&sid_c, Some(&ext_id))
                    })
                    .await;
                }
                BackendEvent::ToolCallStarted {
                    call_id,
                    tool_name,
                    input_summary,
                    target,
                    detail,
                } => {
                    let (action, _, _) =
                        forward_scope.classify(&tool_name, &serde_json::Value::Null);
                    if !matches!(action, ToolActionKind::Read | ToolActionKind::Search) {
                        forward_scope.used_tools.store(true, Ordering::Relaxed);
                    }
                    if let Ok(mut recorder) = forward_scope.recorder.lock() {
                        recorder.record_tool_started(
                            &call_id,
                            &tool_name,
                            &input_summary,
                            detail.as_deref(),
                            action,
                        );
                    }
                    if action == ToolActionKind::Edit && forward_backend != BackendKind::Native {
                        edits.insert(call_id.clone(), (tool_name.clone(), input_summary.clone()));
                    }
                    // External CLIs run some commands without asking. The native agent
                    // always asks first.
                    if action == ToolActionKind::Shell && forward_backend != BackendKind::Native {
                        let prompted = forward_scope.prompted_commands.lock().await;
                        if !prompted.contains(&command_key(&input_summary)) {
                            forward
                                .checkpoint_before_shell(&forward_scope, &input_summary)
                                .await;
                        }
                    }
                    let is_browser_bridge = browser::bridge_tool(&tool_name).is_some()
                        || crate::permissions::BROWSER_TOOLS.contains(&tool_name.as_str());
                    let clean_summary = if browser::bridge_tool(&tool_name).is_some() {
                        String::new()
                    } else {
                        zeal_protocol::sanitize_single_line_text(&redact_secrets(&input_summary))
                    };
                    let clean_target = if browser::bridge_tool(&tool_name).is_some() {
                        None
                    } else {
                        target
                            .map(|t| zeal_protocol::sanitize_single_line_text(&redact_secrets(&t)))
                            .filter(|t| !t.is_empty())
                    };
                    let clean_detail = if is_browser_bridge {
                        None
                    } else {
                        detail
                            .map(|d| zeal_protocol::sanitize_terminal_text(&redact_secrets(&d)))
                            .filter(|d| !d.is_empty())
                    };
                    in_flight.insert(
                        call_id.clone(),
                        InFlightTool {
                            tool_name: tool_name.clone(),
                            target: clean_target.clone(),
                            detail: clean_detail.clone(),
                            started_at: std::time::Instant::now(),
                            redactor: zeal_protocol::StreamRedactor::new(),
                            sanitizer: zeal_protocol::StreamTerminalSanitizer::new(),
                            emitted_inline_bytes: 0,
                            retained: String::new(),
                            total_bytes: 0,
                            truncated_at_capture: false,
                            streamed_any: false,
                            is_browser_bridge,
                        },
                    );
                    forward
                        .emit(
                            &forward_sid,
                            ServerEvent::ToolCallStarted {
                                call_id,
                                tool_name,
                                input_summary: clean_summary,
                                target: clean_target,
                                detail: clean_detail,
                            },
                        )
                        .await;
                }
                BackendEvent::ToolCallOutput {
                    call_id,
                    chunk,
                    is_error,
                } => {
                    if let Some(state) = in_flight.get_mut(&call_id) {
                        if state.is_browser_bridge {
                            continue;
                        }
                        let redacted = state.redactor.push(chunk.as_bytes());
                        let clean = state.sanitizer.push(&redacted);
                        if !clean.is_empty() {
                            state.streamed_any = true;
                            if let Ok(mut recorder) = forward_scope.recorder.lock() {
                                recorder.record_tool_output(&call_id, &clean);
                            }
                            append_bounded(
                                &mut state.retained,
                                &mut state.total_bytes,
                                &mut state.truncated_at_capture,
                                tool_cfg.max_retained_bytes,
                                &clean,
                            );
                            let inline_left = tool_cfg
                                .inline_event_bytes
                                .saturating_sub(state.emitted_inline_bytes);
                            if inline_left > 0 {
                                let emit_slice = slice_utf8_prefix(&clean, inline_left);
                                if !emit_slice.is_empty() {
                                    state.emitted_inline_bytes += emit_slice.len();
                                    forward
                                        .emit(
                                            &forward_sid,
                                            ServerEvent::ToolCallOutput {
                                                call_id,
                                                chunk: emit_slice.to_string(),
                                                is_error,
                                            },
                                        )
                                        .await;
                                }
                            }
                        }
                    } else {
                        let clean = zeal_protocol::sanitize_terminal_text(&redact_secrets(&chunk));
                        if !clean.is_empty() {
                            let emit_slice = slice_utf8_prefix(&clean, tool_cfg.inline_event_bytes);
                            forward
                                .emit(
                                    &forward_sid,
                                    ServerEvent::ToolCallOutput {
                                        call_id,
                                        chunk: emit_slice.to_string(),
                                        is_error,
                                    },
                                )
                                .await;
                        }
                    }
                }
                BackendEvent::ToolCallCompleted {
                    call_id,
                    is_error,
                    summary,
                    mut status,
                    output,
                    total_output_bytes,
                    truncated: event_truncated,
                } => {
                    let finished_edit = edits.remove(&call_id);
                    let state = in_flight.remove(&call_id);
                    let clean_summary =
                        zeal_protocol::sanitize_single_line_text(&redact_secrets(&summary));

                    let (
                        duration_ms,
                        output_preview,
                        total_bytes_opt,
                        truncated,
                        has_more_output,
                        persist_detail,
                    ) = if let Some(mut st) = state {
                        let duration_ms = st.started_at.elapsed().as_millis() as u64;
                        if matches!(
                            status,
                            zeal_protocol::ToolCallStatus::Failed
                                | zeal_protocol::ToolCallStatus::Denied
                        ) && let Ok(mut denied) = forward_scope.denied_tools.lock()
                            && let Some(pos) = denied.iter().position(|t| t == &st.tool_name)
                        {
                            denied.remove(pos);
                            status = zeal_protocol::ToolCallStatus::Denied;
                        }
                        if !st.is_browser_bridge {
                            let tail_redacted = st.redactor.finish();
                            let mut tail = st.sanitizer.push(&tail_redacted);
                            tail.push_str(&st.sanitizer.finish());
                            if !tail.is_empty() {
                                st.streamed_any = true;
                                append_bounded(
                                    &mut st.retained,
                                    &mut st.total_bytes,
                                    &mut st.truncated_at_capture,
                                    tool_cfg.max_retained_bytes,
                                    &tail,
                                );
                                let inline_left = tool_cfg
                                    .inline_event_bytes
                                    .saturating_sub(st.emitted_inline_bytes);
                                if inline_left > 0 {
                                    let emit_slice = slice_utf8_prefix(&tail, inline_left);
                                    if !emit_slice.is_empty() {
                                        st.emitted_inline_bytes += emit_slice.len();
                                        forward
                                            .emit(
                                                &forward_sid,
                                                ServerEvent::ToolCallOutput {
                                                    call_id: call_id.clone(),
                                                    chunk: emit_slice.to_string(),
                                                    is_error,
                                                },
                                            )
                                            .await;
                                    }
                                }
                            }
                            if !st.streamed_any
                                && let Some(raw_out) = output
                            {
                                let clean = zeal_protocol::sanitize_terminal_text(&redact_secrets(
                                    &raw_out,
                                ));
                                append_bounded(
                                    &mut st.retained,
                                    &mut st.total_bytes,
                                    &mut st.truncated_at_capture,
                                    tool_cfg.max_retained_bytes,
                                    &clean,
                                );
                            }
                        }
                        let total_bytes =
                            total_output_bytes.map_or(st.total_bytes, |n| n.max(st.total_bytes));
                        let (output_preview, delivered_bytes) = if st.streamed_any {
                            (None, st.emitted_inline_bytes)
                        } else if st.retained.is_empty() {
                            (None, 0)
                        } else {
                            let slice =
                                slice_utf8_prefix(&st.retained, tool_cfg.inline_event_bytes);
                            (Some(slice.to_string()), slice.len())
                        };
                        let has_more = st.retained.len() > delivered_bytes;
                        let truncated = st.truncated_at_capture || has_more || event_truncated;
                        let persist = if !st.is_browser_bridge
                            && (has_more || st.detail.is_some() || st.truncated_at_capture)
                        {
                            Some(PendingToolDetail {
                                target: st.target,
                                detail_text: st.detail,
                                output_text: st.retained,
                                total_bytes,
                                truncated_at_capture: st.truncated_at_capture,
                            })
                        } else {
                            None
                        };
                        (
                            Some(duration_ms),
                            output_preview,
                            (total_bytes > 0).then_some(total_bytes),
                            truncated,
                            has_more,
                            persist,
                        )
                    } else {
                        let clean_out = output
                            .map(|o| zeal_protocol::sanitize_terminal_text(&redact_secrets(&o)))
                            .filter(|o| !o.is_empty());
                        let total = clean_out
                            .as_ref()
                            .map(|o| o.len() as u64)
                            .or(total_output_bytes);
                        let preview = clean_out
                            .as_deref()
                            .map(|o| slice_utf8_prefix(o, tool_cfg.inline_event_bytes).to_string());
                        let truncated = event_truncated
                            || clean_out
                                .as_ref()
                                .is_some_and(|o| o.len() > tool_cfg.inline_event_bytes);
                        (None, preview, total, truncated, false, None)
                    };

                    let final_output_for_summary: Option<String> = persist_detail
                        .as_ref()
                        .map(|d| d.output_text.clone())
                        .or_else(|| output_preview.clone());
                    let completed_is_error = is_error
                        || matches!(
                            status,
                            zeal_protocol::ToolCallStatus::Failed
                                | zeal_protocol::ToolCallStatus::Denied
                        );
                    if let Ok(mut recorder) = forward_scope.recorder.lock() {
                        recorder.record_tool_completed(
                            &call_id,
                            status,
                            completed_is_error,
                            &clean_summary,
                            final_output_for_summary.as_deref(),
                        );
                    }
                    forward
                        .emit_tool_completed_with_detail(
                            &forward_sid,
                            &call_id,
                            ServerEvent::ToolCallCompleted {
                                call_id: call_id.clone(),
                                is_error: completed_is_error,
                                summary: clean_summary,
                                status: Some(status),
                                duration_ms,
                                output_preview,
                                total_output_bytes: total_bytes_opt,
                                truncated,
                                has_more_output,
                            },
                            persist_detail,
                        )
                        .await;
                    if let Some((tool_name, input_summary)) = finished_edit
                        && !completed_is_error
                    {
                        if let Ok(mut recorder) = forward_scope.recorder.lock() {
                            recorder.record_edit_succeeded();
                        }
                        // The CLI already has the tool result, so the failure is only
                        // recorded here.
                        let input = serde_json::json!({ "summary": input_summary });
                        forward
                            .run_post_edit_hooks(&forward_scope, &tool_name, &input)
                            .await;
                    }
                }
                BackendEvent::ModelReported(raw) => {
                    if let Some(model) = background::sanitize_reported_model(&raw) {
                        let changed = forward_scope
                            .recorder
                            .lock()
                            .map(|mut rec| rec.record_model(&model))
                            .unwrap_or(false);
                        if changed {
                            forward
                                .emit(
                                    &forward_sid,
                                    ServerEvent::ModelReported {
                                        report: zeal_protocol::ModelReport {
                                            turn_seq: forward_scope.turn_seq,
                                            backend: forward_backend,
                                            requested: forward_scope.requested_model.clone(),
                                            model,
                                        },
                                    },
                                )
                                .await;
                        }
                    }
                }
                BackendEvent::UsageUpdated {
                    input_tokens,
                    cached_tokens,
                    output_tokens,
                    cost_micros,
                    ..
                } => {
                    if let Ok(mut usage) = forward_scope.usage.lock() {
                        usage.add(input_tokens, cached_tokens, output_tokens, cost_micros);
                    }
                    emit(ev).await;
                }
                BackendEvent::RateLimitHit {
                    reset_at_unix,
                    message,
                } => {
                    forward
                        .report_rate_limit(
                            &forward_sid,
                            forward_backend,
                            forward_scope.account.as_deref(),
                            reset_at_unix,
                            &message,
                        )
                        .await;
                }
                // `TurnCompleted` is reported by the engine once the verification gate has
                // passed.
                other => emit(other).await,
            }
        }

        // Drain any in-flight tool calls that never emitted ToolCallCompleted (e.g.
        // turn cancellation or abrupt backend exit) so neither live UI nor replay leaves
        // zombie Running entries.
        let cancelled = forward_scope.cancel.is_cancelled();
        let (drain_status, drain_is_error, drain_summary) = if cancelled {
            (
                zeal_protocol::ToolCallStatus::Cancelled,
                false,
                "Cancelled".to_string(),
            )
        } else {
            (
                zeal_protocol::ToolCallStatus::Failed,
                true,
                "Interrupted".to_string(),
            )
        };
        for (call_id, mut st) in in_flight {
            let duration_ms = st.started_at.elapsed().as_millis() as u64;
            if !st.is_browser_bridge {
                let tail_redacted = st.redactor.finish();
                let mut tail = st.sanitizer.push(&tail_redacted);
                tail.push_str(&st.sanitizer.finish());
                if !tail.is_empty() {
                    st.streamed_any = true;
                    append_bounded(
                        &mut st.retained,
                        &mut st.total_bytes,
                        &mut st.truncated_at_capture,
                        tool_cfg.max_retained_bytes,
                        &tail,
                    );
                    let inline_left = tool_cfg
                        .inline_event_bytes
                        .saturating_sub(st.emitted_inline_bytes);
                    if inline_left > 0 {
                        let emit_slice = slice_utf8_prefix(&tail, inline_left);
                        if !emit_slice.is_empty() {
                            st.emitted_inline_bytes += emit_slice.len();
                            forward
                                .emit(
                                    &forward_sid,
                                    ServerEvent::ToolCallOutput {
                                        call_id: call_id.clone(),
                                        chunk: emit_slice.to_string(),
                                        is_error: false,
                                    },
                                )
                                .await;
                        }
                    }
                }
            }
            let delivered_bytes = st.emitted_inline_bytes;
            let has_more = st.retained.len() > delivered_bytes;
            let truncated = st.truncated_at_capture || has_more;
            let persist_detail = if !st.is_browser_bridge
                && (has_more || st.detail.is_some() || st.truncated_at_capture)
            {
                Some(PendingToolDetail {
                    target: st.target,
                    detail_text: st.detail,
                    output_text: st.retained,
                    total_bytes: st.total_bytes,
                    truncated_at_capture: st.truncated_at_capture,
                })
            } else {
                None
            };
            forward
                .emit_tool_completed_with_detail(
                    &forward_sid,
                    &call_id,
                    ServerEvent::ToolCallCompleted {
                        call_id: call_id.clone(),
                        is_error: drain_is_error,
                        summary: drain_summary.clone(),
                        status: Some(drain_status),
                        duration_ms: Some(duration_ms),
                        output_preview: None,
                        total_output_bytes: (st.total_bytes > 0).then_some(st.total_bytes),
                        truncated,
                        has_more_output: has_more,
                    },
                    persist_detail,
                )
                .await;
        }
    });

    let on_spawn = Some(Arc::clone(&scope.on_spawn));
    let result = backend
        .run_turn(
            request,
            ev_tx,
            on_permission,
            on_spawn,
            scope.cancel.clone(),
        )
        .await;
    let _ = forward_task.await;
    result
}

pub(crate) async fn persist_and_broadcast(
    store: &Arc<EventStore>,
    write_lock: &Mutex<()>,
    tx: &broadcast::Sender<EventEnvelope>,
    session_id: &str,
    event: ServerEvent,
) -> Result<EventEnvelope, CoreError> {
    let _guard = write_lock.lock().await;
    let store_clone = Arc::clone(store);
    let sid = session_id.to_string();
    let envelope =
        tokio::task::spawn_blocking(move || store_clone.append_event(&sid, None, &event))
            .await
            .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;
    let _ = tx.send(envelope.clone());
    Ok(envelope)
}

/// Prefixes `prompt` with a transcript of the live conversation before `before_seq`.
fn seed_prompt(events: &[EventEnvelope], before_seq: u64, prompt: &str) -> String {
    let mut transcript = String::new();
    let mut in_reply = false;
    for env in events.iter().filter(|env| env.seq < before_seq) {
        match &env.event {
            ServerEvent::UserMessage { content }
            | ServerEvent::VerificationFailed {
                feedback: content, ..
            } => {
                transcript.push_str(&format!("\n\nUser: {content}"));
                in_reply = false;
            }
            ServerEvent::TokenDelta { text } => {
                if !in_reply {
                    transcript.push_str("\n\nAssistant: ");
                    in_reply = true;
                }
                transcript.push_str(text);
            }
            ServerEvent::ToolCallStarted {
                tool_name,
                input_summary,
                ..
            } => {
                transcript.push_str(&format!("\n[used {tool_name}: {input_summary}]"));
                in_reply = false;
            }
            _ => {}
        }
    }
    let transcript = redact_secrets(transcript.trim());
    if transcript.is_empty() {
        return prompt.to_string();
    }
    // Keep the end: the most recent exchange matters most.
    let excess = transcript.chars().count().saturating_sub(MAX_SEED_CHARS);
    let recent: String = transcript.chars().skip(excess).collect();
    let recent = without_mentions(&recent);
    let omitted = if excess > 0 {
        "[earlier part omitted]\n"
    } else {
        ""
    };
    format!(
        "The user rewound this session. The files are back in the state they had at \
         the end of the conversation below.\n\n<conversation>\n{omitted}{recent}\n\
         </conversation>\n\n{prompt}"
    )
}

/// Turns an automatic approval into a prompt when the command cannot be undone.
fn require_approval_without_checkpoint(
    verdict: BrokerVerdict,
    command: &str,
    raw_args_json: &str,
    reason: &str,
) -> BrokerVerdict {
    let (summary, detail, rule_matched) = match verdict {
        BrokerVerdict::Allow { rule_matched } => (
            format!("Run: {}", redact_secrets(&one_line(command))),
            if raw_args_json.trim().is_empty() {
                redact_secrets(command)
            } else {
                redact_secrets(raw_args_json)
            },
            rule_matched,
        ),
        BrokerVerdict::Ask {
            summary,
            detail,
            rule_matched,
        } => (summary, detail, rule_matched),
        deny @ BrokerVerdict::Deny { .. } => return deny,
    };
    BrokerVerdict::Ask {
        summary: format!("[no checkpoint: {reason}] {summary}"),
        detail,
        rule_matched: format!("checkpoint_failed:{rule_matched}"),
    }
}

fn build_request_details(
    req: &ToolPermissionRequest,
    rule_matched: &str,
    workspace_root: Option<&Path>,
) -> zeal_protocol::PermissionRequestDetails {
    let allow_session =
        !(req.tool_name == "save_memory" || req.tool_name.eq_ignore_ascii_case("skill"));
    let session_scope = allow_session.then(|| {
        let base = format!(
            "All non-protected {} ({}) calls in this session",
            req.tool_name,
            req.action.as_str()
        );
        if matches!(
            rule_matched,
            "protected_secret_path" | "protected_control_path" | "workspace_escape"
        ) {
            format!("{base}; protected or outside-workspace paths still ask")
        } else {
            base
        }
    });
    zeal_protocol::PermissionRequestDetails {
        command: req.command.as_deref().map(redact_secrets),
        paths: crate::permissions::collect_request_paths(req, workspace_root),
        allow_session,
        session_scope,
        rule: Some(rule_matched.to_string()),
    }
}

/// Identifies a shell command across the permission query, which has the full text,
/// and the tool event, which has only its truncated first line.
fn command_key(command: &str) -> String {
    redact_secrets(command)
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(100)
        .collect()
}

async fn evaluate_and_await_permission(
    shared: EngineShared,
    scope: Arc<TurnScope>,
    cleanup_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    query: BackendPermissionQuery,
    cancel: CancellationToken,
) -> BackendPermissionReply {
    let session_id = scope.session_id.clone();
    let backend_name = scope.backend_name.clone();
    let (action, target_paths, command) = scope.classify(&query.tool_name, &query.input);
    // Hooks, the audit and stored events see no typed text, expression or query of a
    // browser call. The call itself keeps its input.
    let raw = query.input.to_string();
    let storable = crate::permissions::storable_args(&backend_name, &query.tool_name, &raw);
    let safe_input = match &storable {
        std::borrow::Cow::Borrowed(_) => None,
        std::borrow::Cow::Owned(safe) => serde_json::from_str(safe).ok(),
    };
    // An agent over ACP names a browser tool only by the form of its arguments, which other
    // tools can have too. So hooks and the person who is asked get the input as it is.
    let known = crate::permissions::is_browser_call(&backend_name, &query.tool_name);
    let safe_input = safe_input.filter(|_: &serde_json::Value| known);
    let raw_args_json = storable.into_owned();
    let perm_req = ToolPermissionRequest {
        session_id,
        agent_id: None,
        backend: backend_name,
        tool_name: query.tool_name.clone(),
        action,
        target_paths,
        command,
        raw_args_json,
    };

    let mut verdict = shared.broker.evaluate_with_overlay(
        scope.autonomy_mode,
        &scope.workspace_root,
        &perm_req,
        &scope.policy.overlay,
    );
    if !matches!(verdict, BrokerVerdict::Deny { .. })
        && let Some(denial) = shared
            .denied_by_hook(
                &scope,
                action,
                &query.tool_name,
                safe_input.as_ref().unwrap_or(&query.input),
            )
            .await
    {
        verdict = denial;
    }
    let shell_command = (action == ToolActionKind::Shell
        && !matches!(verdict, BrokerVerdict::Deny { .. }))
    .then(|| perm_req.command.clone().unwrap_or_default());
    if let Some(command) = &shell_command {
        let mut prompted = scope.prompted_commands.lock().await;
        prompted.insert(command_key(command));
        if let Some(reason) = shared.checkpoint_before_shell(&scope, command).await {
            verdict = require_approval_without_checkpoint(
                verdict,
                command,
                &perm_req.raw_args_json,
                &reason,
            );
        }
    }

    let tool_name_for_deny = query.tool_name.clone();
    let command_for_recorder = perm_req.command.clone();
    let reply = resolve_permission(
        &shared.store,
        perm_req,
        query,
        verdict,
        &cancel,
        PermissionTarget::Turn {
            shared: &shared,
            scope: &scope,
            shell_command,
            cleanup_tasks,
        },
    )
    .await;
    let allowed = matches!(reply, BackendPermissionReply::Allow { .. });
    if let Some(cmd) = &command_for_recorder
        && let Ok(mut recorder) = scope.recorder.lock()
    {
        recorder.record_permission_outcome(cmd, allowed);
    }
    if !scope.is_native()
        && !allowed
        && let Ok(mut denied) = scope.denied_tools.lock()
    {
        denied.push(tool_name_for_deny);
    }
    reply
}

enum PermissionTarget<'a> {
    Turn {
        shared: &'a EngineShared,
        scope: &'a TurnScope,
        shell_command: Option<String>,
        cleanup_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    },
    Task {
        queue: &'a TaskQueueScheduler,
        workspace_root: &'a Path,
    },
    Unattended,
}

async fn audit_decision(
    store: &Arc<EventStore>,
    req: &ToolPermissionRequest,
    decision: PermissionDecision,
    rule_matched: String,
    who: &str,
) {
    record_audit(
        store,
        PermissionAuditRecord {
            id: Uuid::new_v4().to_string(),
            session_id: req.session_id.clone(),
            agent_id: req.agent_id.clone(),
            backend: req.backend.clone(),
            tool_name: req.tool_name.clone(),
            args_json: req.raw_args_json.clone(),
            decision,
            rule_matched,
            decided_by: who.into(),
            created_at: now_unix_secs(),
        },
    )
    .await;
}

async fn resolve_permission(
    store: &Arc<EventStore>,
    req: ToolPermissionRequest,
    query: BackendPermissionQuery,
    verdict: BrokerVerdict,
    cancel: &CancellationToken,
    target: PermissionTarget<'_>,
) -> BackendPermissionReply {
    match verdict {
        BrokerVerdict::Allow { rule_matched } => {
            audit_decision(
                store,
                &req,
                PermissionDecision::AllowOnce,
                rule_matched,
                "broker:auto",
            )
            .await;
            BackendPermissionReply::Allow {
                updated_input: Some(query.input),
            }
        }
        BrokerVerdict::Deny {
            reason,
            rule_matched,
        } => {
            audit_decision(
                store,
                &req,
                PermissionDecision::Deny,
                rule_matched,
                "broker:policy",
            )
            .await;
            BackendPermissionReply::Deny { message: reason }
        }
        BrokerVerdict::Ask {
            summary,
            detail,
            rule_matched,
        } => {
            let (
                pending_permissions,
                session_activity,
                write_lock,
                tx,
                live_questions,
                cleanup_tasks,
            ) = match &target {
                PermissionTarget::Turn {
                    shared,
                    cleanup_tasks,
                    ..
                } => (
                    &shared.pending_permissions,
                    &shared.session_activity,
                    &shared.write_lock,
                    &shared.tx,
                    &shared.live_questions,
                    cleanup_tasks.clone(),
                ),
                PermissionTarget::Task { queue, .. } => (
                    &queue.deps.pending_permissions,
                    &queue.deps.session_activity,
                    &queue.deps.write_lock,
                    &queue.deps.tx,
                    &queue.deps.live_questions,
                    Default::default(),
                ),
                PermissionTarget::Unattended => {
                    audit_decision(
                        store,
                        &req,
                        PermissionDecision::Deny,
                        rule_matched,
                        "unattended",
                    )
                    .await;
                    return BackendPermissionReply::Deny {
                        message: format!("unattended agent requires approval: {summary}"),
                    };
                }
            };
            let session_id = &req.session_id;
            let live_detail =
                crate::permissions::live_detail(&req.backend, &req.tool_name, &query.input);
            let request_id = Uuid::new_v4().to_string();
            let (resp_tx, resp_rx) = oneshot::channel();
            {
                let mut map = pending_permissions.lock().await;
                map.insert(
                    request_id.clone(),
                    PendingPermission {
                        session_id: session_id.clone(),
                        tool_name: query.tool_name.clone(),
                        action: req.action,
                        responder: resp_tx,
                    },
                );
            }
            session_activity.inc_approval(session_id, tx);

            let mut guard = PendingPermissionGuard {
                pending_permissions: Arc::clone(pending_permissions),
                session_activity: Arc::clone(session_activity),
                cleanup_tasks,
                store: Arc::clone(store),
                write_lock: Arc::clone(write_lock),
                tx: tx.clone(),
                request_id: request_id.clone(),
                session_id: session_id.clone(),
                backend_name: req.backend.clone(),
                tool_name: query.tool_name.clone(),
                raw_args_json: req.raw_args_json.clone(),
                rule_matched: rule_matched.clone(),
                completed: false,
            };

            // The user must see what would run, also what is never stored.
            let (detail, stored_detail) = match live_detail {
                Some(live) => (live, Some(detail)),
                None => (detail, None),
            };
            let workspace_root = match &target {
                PermissionTarget::Turn { scope, .. } => Some(scope.workspace_root.as_path()),
                PermissionTarget::Task { workspace_root, .. } => Some(*workspace_root),
                PermissionTarget::Unattended => None,
            };
            let details = build_request_details(&req, &rule_matched, workspace_root);
            let open = questions::ask(
                store,
                write_lock,
                tx,
                live_questions,
                Question {
                    session_id: session_id.clone(),
                    request_id: request_id.clone(),
                    tool_name: query.tool_name.clone(),
                    summary: summary.clone(),
                    detail,
                    stored_detail,
                    details: Some(details),
                },
            )
            .await;

            match &target {
                PermissionTarget::Task { queue, .. } => {
                    queue.on_permission_requested(session_id, &summary).await;
                }
                PermissionTarget::Turn { shared, .. } => shared.queue.notify_approval(&summary),
                PermissionTarget::Unattended => {}
            }
            let (decision, deny_reason, decided_by) = tokio::select! {
                () = cancel.cancelled() => {
                    let mut map = pending_permissions.lock().await;
                    map.remove(&request_id);
                    (PermissionDecision::Deny, Some("turn cancelled".to_string()), "cancelled")
                }
                res = resp_rx => match res {
                    Ok((dec, reason, who)) => (dec, reason, who),
                    Err(_) => (PermissionDecision::Deny, Some("permission channel closed".to_string()), "cancelled"),
                }
            };

            guard.completed = true;
            session_activity.dec_approval(session_id, None, tx);
            drop(open);

            // Files may have changed while the prompt was open.
            if decision != PermissionDecision::Deny
                && let PermissionTarget::Turn {
                    shared,
                    scope,
                    shell_command: Some(command),
                    ..
                } = &target
            {
                shared.checkpoint_before_shell(scope, command).await;
            }

            audit_decision(store, &req, decision, rule_matched, decided_by).await;
            let _ = persist_and_broadcast(
                store,
                write_lock,
                tx,
                session_id,
                ServerEvent::PermissionResolved {
                    request_id,
                    decision,
                    decided_by: decided_by.to_string(),
                },
            )
            .await;

            if let PermissionTarget::Task { queue, .. } = target
                && !cancel.is_cancelled()
            {
                queue.on_permission_resolved(session_id).await;
            }
            match decision {
                PermissionDecision::AllowOnce | PermissionDecision::AllowSession => {
                    BackendPermissionReply::Allow {
                        updated_input: Some(query.input),
                    }
                }
                PermissionDecision::Deny => BackendPermissionReply::Deny {
                    message: deny_reason.unwrap_or_else(|| "denied by user".to_string()),
                },
            }
        }
    }
}

async fn record_audit(store: &Arc<EventStore>, entry: PermissionAuditRecord) {
    let s = Arc::clone(store);
    let _ = tokio::task::spawn_blocking(move || s.record_permission_audit(&entry)).await;
}

/// Resolves an ACP agent configuration respecting Workspace Trust (D19).
///
/// Precedence: global user `[acp.agents.*]` -> built-in presets (`agy`,
/// `gemini`, `opencode`) -> project `.zeal/config.toml` `[acp.agents.*]`
/// (ONLY when `trust.state == WorkspaceTrustState::Trusted`).
pub(crate) fn resolve_acp_agent_config(
    acp: &AcpSettings,
    agent_name: &str,
    trust: &WorkspaceTrust,
) -> Result<AcpAgentConfig, String> {
    let name = agent_name.trim();
    if name.is_empty() {
        return Err("ACP agent name must not be empty".to_string());
    }
    if let Some(entry) = acp.agents.get(name) {
        return Ok(acp_entry_to_config(name, entry));
    }
    if let Some(preset) = builtin_acp_presets().into_iter().find(|p| p.name == name) {
        return Ok(preset);
    }
    if trust.state == WorkspaceTrustState::Trusted {
        if let Some(entry) = trust.policy.acp_agents.get(name) {
            return Ok(acp_entry_to_config(name, entry));
        }
    } else if trust.state.is_restricted() {
        return Err(format!(
            "ACP agent '{name}' is not built-in or globally configured; \
             project-defined [acp.agents.*] binaries require Workspace Trust (D19)"
        ));
    }
    Err(format!(
        "unknown ACP agent '{name}' (available built-ins: agy, gemini, opencode)"
    ))
}

fn acp_entry_to_config(name: &str, entry: &crate::config::AcpAgentEntry) -> AcpAgentConfig {
    AcpAgentConfig {
        name: name.to_string(),
        command: PathBuf::from(&entry.command),
        args: entry.args.clone(),
        env: entry
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        permission_timeout: zeal_agents::acp::DEFAULT_ACP_PERMISSION_TIMEOUT,
    }
}

/// The first characters of `raw` that can be part of a branch name, or `fallback`.
pub(crate) fn short_ident(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(12)
        .collect();
    let trimmed = cleaned.trim_start_matches('-');
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
    .to_string()
}

pub(super) fn to_protocol_file_diff(file: WorkspaceFileDiff) -> FileDiff {
    FileDiff {
        path: file.path,
        status: match file.status {
            WorkspaceFileDiffStatus::Added => FileDiffStatus::Added,
            WorkspaceFileDiffStatus::Modified => FileDiffStatus::Modified,
            WorkspaceFileDiffStatus::Deleted => FileDiffStatus::Deleted,
        },
        hunks: file
            .hunks
            .into_iter()
            .map(|h| DiffHunk {
                id: h.id,
                old_start: h.old_start,
                old_lines: h.old_lines,
                new_start: h.new_start,
                new_lines: h.new_lines,
                lines: h
                    .lines
                    .into_iter()
                    .map(|l| DiffLine {
                        kind: match l.kind {
                            WorkspaceDiffLineKind::Context => DiffLineKind::Context,
                            WorkspaceDiffLineKind::Add => DiffLineKind::Add,
                            WorkspaceDiffLineKind::Remove => DiffLineKind::Remove,
                        },
                        content: l.content,
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Upper limit on entries returned by a single `ListWorkspaceFiles` query.
const MAX_WORKSPACE_LIST_ENTRIES: usize = 1000;

/// Streaming scan cap for `ReadWorkspaceFile` so huge files never load into memory.
const MAX_FILE_VIEW_SCAN_BYTES: usize = 4 * 1024 * 1024;

/// Uniform error returned for protected, escaping, or invalid paths so error
/// messages never reveal whether a protected file exists on disk.
const PROTECTED_OR_INVALID_PATH_ERR: &str = "access to path is not allowed";

struct WorkspaceFileRead {
    start_line: usize,
    total_lines: usize,
    truncated: bool,
    content: String,
}

/// Returns an extended-length (`\\?\`) Windows path when `path` is absolute and
/// close to or past `MAX_PATH` so `std::fs` calls succeed even without the
/// Windows LongPathsEnabled registry setting. Policy/display paths stay stripped.
#[cfg(windows)]
fn windows_fs_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    use std::borrow::Cow;
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.encode_utf16().count() < 248 {
        return Cow::Borrowed(path);
    }
    if let Some(unc) = raw.strip_prefix(r"\\") {
        Cow::Owned(PathBuf::from(format!(r"\\?\UNC\{unc}")))
    } else if path.is_absolute() {
        Cow::Owned(PathBuf::from(format!(r"\\?\{raw}")))
    } else {
        Cow::Borrowed(path)
    }
}

#[cfg(not(windows))]
fn windows_fs_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    std::borrow::Cow::Borrowed(path)
}

#[cfg(windows)]
fn strip_windows_verbatim(path: &Path) -> std::borrow::Cow<'_, Path> {
    use std::borrow::Cow;
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(PathBuf::from(format!(r"\\{unc}")))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        Cow::Owned(PathBuf::from(rest))
    } else {
        Cow::Borrowed(path)
    }
}

#[cfg(not(windows))]
fn strip_windows_verbatim(path: &Path) -> std::borrow::Cow<'_, Path> {
    std::borrow::Cow::Borrowed(path)
}

fn list_workspace_directory(
    workspace_root: &Path,
    req_path: Option<&str>,
    broker: &PermissionBroker,
    overlay: &PolicyOverlay,
    globs: &[String],
) -> Result<(Option<String>, Vec<WorkspaceFileEntry>), String> {
    let canonical_ws = canonicalize_with_ancestors(workspace_root);
    let (norm_path, target_dir) = match req_path
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".")
    {
        Some(raw) => {
            let (rel, canonical) = pins::resolve_and_validate_path(workspace_root, raw, globs)
                .map_err(|_| PROTECTED_OR_INVALID_PATH_ERR.to_string())?;
            if broker.is_protected_read_path(&canonical, &canonical_ws, overlay) {
                return Err(PROTECTED_OR_INVALID_PATH_ERR.to_string());
            }
            if !windows_fs_path(&canonical).is_dir() {
                return Err("path is not a directory".to_string());
            }
            (Some(rel), canonical)
        }
        None => (None, canonical_ws.clone()),
    };

    let fs_target_dir = windows_fs_path(&target_dir);
    let mut builder = ignore::WalkBuilder::new(fs_target_dir.as_ref());
    builder
        .max_depth(Some(1))
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .add_custom_ignore_filename(".zealignore");

    let mut entries = Vec::new();
    for entry in builder.build() {
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let entry_path = entry.path();
        let stripped_entry = strip_windows_verbatim(entry_path);
        let Some(raw_rel_path) =
            crate::context::strip_workspace_prefix(&stripped_entry, &canonical_ws).or_else(|| {
                crate::context::strip_workspace_prefix(&stripped_entry, workspace_root)
            })
        else {
            continue;
        };
        let display_rel = raw_rel_path.to_string_lossy().replace('\\', "/");
        if display_rel.is_empty() || is_excluded(&display_rel, globs) {
            continue;
        }

        // Resolve links/junctions and ensure the target stays inside the workspace
        // and is not protected.
        let canonical_entry = canonicalize_with_ancestors(entry_path);
        let Some(resolved_rel_path) =
            crate::context::strip_workspace_prefix(&canonical_entry, &canonical_ws)
        else {
            continue;
        };
        let resolved_rel = resolved_rel_path.to_string_lossy().replace('\\', "/");
        if (!resolved_rel.is_empty() && is_excluded(&resolved_rel, globs))
            || broker.is_protected_read_path(&canonical_entry, &canonical_ws, overlay)
        {
            continue;
        }

        let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
        let size_bytes = if is_dir {
            None
        } else {
            entry.metadata().ok().map(|m| m.len())
        };
        entries.push(WorkspaceFileEntry {
            path: display_rel,
            is_dir,
            size_bytes,
        });
    }

    entries.sort_by(|a, b| {
        (!a.is_dir)
            .cmp(&(!b.is_dir))
            .then_with(|| {
                a.path
                    .to_ascii_lowercase()
                    .cmp(&b.path.to_ascii_lowercase())
            })
            .then_with(|| a.path.cmp(&b.path))
    });
    entries.truncate(MAX_WORKSPACE_LIST_ENTRIES);

    Ok((norm_path, entries))
}

fn read_workspace_file_bounded(
    workspace_root: &Path,
    raw_path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    broker: &PermissionBroker,
    overlay: &PolicyOverlay,
    globs: &[String],
) -> Result<WorkspaceFileRead, String> {
    use std::io::{BufRead, BufReader, Read};

    let req_start = start_line.unwrap_or(1).max(1);
    if let Some(end) = end_line
        && end < req_start
    {
        return Err(format!(
            "end_line ({end}) must be >= start_line ({req_start})"
        ));
    }

    let canonical_ws = canonicalize_with_ancestors(workspace_root);
    let (_, canonical_target) = pins::resolve_and_validate_file(workspace_root, raw_path, globs)
        .map_err(|_| PROTECTED_OR_INVALID_PATH_ERR.to_string())?;
    if broker.is_protected_read_path(&canonical_target, &canonical_ws, overlay) {
        return Err(PROTECTED_OR_INVALID_PATH_ERR.to_string());
    }

    let fs_target = windows_fs_path(&canonical_target);
    let meta = std::fs::metadata(fs_target.as_ref())
        .map_err(|err| format!("cannot access file: {err}"))?;
    if !meta.is_file() {
        return Err("path is not a regular file".to_string());
    }

    let file = std::fs::File::open(fs_target.as_ref())
        .map_err(|err| format!("cannot open file: {err}"))?;
    let opened_meta = file
        .metadata()
        .map_err(|err| format!("cannot inspect file: {err}"))?;
    if !opened_meta.is_file() {
        return Err("path is not a regular file".to_string());
    }
    // Re-check after opening to guard against symlink/junction swaps.
    let (_, rechecked) = pins::resolve_and_validate_file(workspace_root, raw_path, globs)
        .map_err(|_| PROTECTED_OR_INVALID_PATH_ERR.to_string())?;
    if broker.is_protected_read_path(&rechecked, &canonical_ws, overlay)
        || !pins::is_opened_from(&file, &rechecked)
    {
        return Err(PROTECTED_OR_INVALID_PATH_ERR.to_string());
    }

    let mut reader = BufReader::new(file);
    let mut line_buf: Vec<u8> = Vec::new();
    let mut total_bytes_scanned = 0usize;
    let mut total_lines = 0usize;
    let mut content = String::new();
    let mut lines_emitted = 0usize;
    let mut window_full = false;
    let mut truncated = false;

    loop {
        if total_bytes_scanned >= MAX_FILE_VIEW_SCAN_BYTES {
            truncated = true;
            break;
        }
        line_buf.clear();
        let remaining_scan = MAX_FILE_VIEW_SCAN_BYTES - total_bytes_scanned;
        let max_line_read = remaining_scan.min(zeal_tools::MAX_READ_BYTES + 1);
        let n = (&mut reader)
            .take(max_line_read as u64)
            .read_until(b'\n', &mut line_buf)
            .map_err(|err| format!("cannot read file: {err}"))?;
        if n == 0 {
            break;
        }
        total_bytes_scanned = total_bytes_scanned.saturating_add(n);

        if line_buf.contains(&0) {
            return Err("binary files are not supported".to_string());
        }

        let hit_line_cap = n == max_line_read && !line_buf.ends_with(b"\n");
        let line_text = match std::str::from_utf8(&line_buf) {
            Ok(s) => s,
            Err(err) if hit_line_cap && err.error_len().is_none() => {
                std::str::from_utf8(&line_buf[..err.valid_up_to()]).unwrap_or_default()
            }
            Err(_) => return Err("file is not valid UTF-8".to_string()),
        };

        let trimmed_line = line_text
            .strip_suffix("\r\n")
            .or_else(|| line_text.strip_suffix('\n'))
            .unwrap_or(line_text);

        total_lines += 1;
        let in_window = total_lines >= req_start && end_line.is_none_or(|e| total_lines <= e);
        if in_window && !window_full {
            if lines_emitted >= zeal_tools::MAX_READ_LINES {
                truncated = true;
                window_full = true;
            } else {
                let sep_len = usize::from(lines_emitted > 0);
                if content.len() + sep_len + trimmed_line.len() > zeal_tools::MAX_READ_BYTES {
                    if lines_emitted == 0 {
                        let mut end = zeal_tools::MAX_READ_BYTES.min(trimmed_line.len());
                        while end > 0 && !trimmed_line.is_char_boundary(end) {
                            end -= 1;
                        }
                        content.push_str(&trimmed_line[..end]);
                    }
                    truncated = true;
                    window_full = true;
                } else {
                    if lines_emitted > 0 {
                        content.push('\n');
                    }
                    content.push_str(trimmed_line);
                    lines_emitted += 1;
                }
            }
        }

        if hit_line_cap {
            truncated = true;
            // Skip the rest of the line without keeping it.
            while total_bytes_scanned < MAX_FILE_VIEW_SCAN_BYTES {
                let buffered = reader
                    .fill_buf()
                    .map_err(|err| format!("cannot read file: {err}"))?;
                if buffered.is_empty() {
                    break;
                }
                let line_end = buffered.iter().position(|&b| b == b'\n');
                let used = line_end
                    .map_or(buffered.len(), |at| at + 1)
                    .min(MAX_FILE_VIEW_SCAN_BYTES - total_bytes_scanned);
                if buffered[..used].contains(&0) {
                    return Err("binary files are not supported".to_string());
                }
                reader.consume(used);
                total_bytes_scanned += used;
                if line_end.is_some_and(|at| at < used) {
                    break;
                }
            }
        }
    }

    let actual_start = if total_lines == 0 { 0 } else { req_start };
    Ok(WorkspaceFileRead {
        start_line: actual_start,
        total_lines,
        truncated,
        content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one turn with `binary` as the `binary` setting of `kind` and returns its error.
    async fn cli_turn_error(kind: BackendKind, binary: &str, workspace: &Path) -> String {
        let mut config = ZealConfig::default();
        let backend: Box<dyn AgentBackend> = if kind == BackendKind::Claude {
            config.claude.binary = Some(binary.to_string());
            Box::new(ConfiguredClaude {
                config: LiveConfig::new(config),
                base: ClaudeCodeConfig::default(),
            })
        } else {
            config.codex.binary = Some(binary.to_string());
            Box::new(ConfiguredCodex {
                config: LiveConfig::new(config),
                base: CodexConfig::default(),
            })
        };
        let req = BackendTurnRequest {
            session_id: "s".to_string(),
            workspace_root: workspace.to_path_buf(),
            prompt: "hi".to_string(),
            external_session_id: None,
            model: None,
            effort: None,
            project_config_trusted: true,
            after_tool: None,
            sandbox_policy: None,
            protected_globs: Vec::new(),
            turn_seq: 1,
            allow_auto_compact: false,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint: None,
        };
        let (tx, _rx) = mpsc::channel(4);
        let deny: PermissionCallback = Arc::new(|_| {
            Box::pin(async {
                BackendPermissionReply::Deny {
                    message: String::new(),
                }
            })
        });
        backend
            .run_turn(req, tx, deny, None, CancellationToken::new())
            .await
            .expect_err("the program must be refused")
            .to_string()
    }

    #[tokio::test]
    async fn a_cli_turn_uses_the_binary_setting_but_never_a_workspace_file() {
        let dir = tempfile::TempDir::new().expect("dir");
        let workspace = dir.path().join("ws");
        std::fs::create_dir(&workspace).expect("workspace");
        let planted = workspace.join("cli.exe");
        std::fs::write(&planted, "").expect("planted");
        let missing = dir.path().join("missing.exe");

        for (binary, reason) in [
            (format!(" {} ", missing.display()), "not a file"),
            ("./cli.exe".to_string(), "relative program path"),
            (planted.display().to_string(), "inside the workspace"),
        ] {
            for kind in [BackendKind::Claude, BackendKind::Codex] {
                let err = cli_turn_error(kind, &binary, &workspace).await;
                assert!(err.contains(binary.trim()) && err.contains(reason), "{err}");
            }
        }
    }

    #[test]
    fn one_line_redacts_secrets_crossing_the_truncation_boundary() {
        let pad = "a".repeat(70);
        let cases: Vec<(String, String, &str)> = vec![
            (
                format!("{pad} sk-ant-{}", "x9".repeat(10)),
                "sk-ant-".to_string(),
                "sk-ant-",
            ),
            (
                format!("{pad} sk-{}", "y8".repeat(10)),
                "sk-y8".to_string(),
                "sk-",
            ),
            (
                format!("{pad} ghp_{}", "z7".repeat(10)),
                "ghp_".to_string(),
                "ghp_",
            ),
            (
                format!("{pad} AIza{}", "w6".repeat(10)),
                "AIza".to_string(),
                "AIza",
            ),
            (
                format!("{} Bearer {}", "b".repeat(66), "q5".repeat(10)),
                "q5q5".to_string(),
                "bearer",
            ),
            (
                format!("{pad} {}", "ab".repeat(32)),
                "ababab".to_string(),
                "hex64",
            ),
            (
                format!(
                    "{} -----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----",
                    "c".repeat(65),
                    "m4".repeat(20)
                ),
                "BEGIN".to_string(),
                "pem",
            ),
        ];

        for (input, leaked, label) in cases {
            let summary = one_line(&input);
            assert!(
                !summary.contains(&leaked),
                "{label}: secret leaked into summary: {summary:?}"
            );
            assert!(
                summary.chars().count() <= 80,
                "{label}: summary exceeded 80 chars: {summary:?}"
            );
        }
    }
}
