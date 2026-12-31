//! Hierarchical parent-to-child subagent delegation with worktree isolation,
//! monotonic capability attenuation, and immediate cancel/token revocation (D18, D20).

use crate::CoreError;
use crate::account::account_backend;
use crate::activity;
use crate::bridge::{AgentCapability, CapabilityRegistry};
use crate::config::{CheckpointConfig, LiveConfig, SandboxSettings, ZealConfig};
use crate::engine::background::{Ledger, Permissions, Role, add_usage};
use crate::engine::{
    BackendRegistry, persist_and_broadcast, resolve_acp_agent_config, short_ident,
};
use crate::permissions::{PermissionBroker, redact_secrets};
use crate::sandbox::{SandboxNetwork, apply_account, build_child_sandbox_policy};
use crate::storage::{RootUse, WorktreeUse, WorktreeUses};
use crate::store::{AgentRecord, EventStore, WorktreeRecord, now_unix_secs};
use crate::trust::WorkspaceTrust;
use crate::usage::TurnUsage;
use crate::worktree_location::{WorktreeLocations, verify_worktree_path};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;
use zeal_agents::{
    AcpBackend, AgentBackend, BackendEvent, BackendTurnRequest, BridgeEndpointConfig,
};
use zeal_protocol::{
    ActivityKind, AutonomyMode, BackendKind, EventEnvelope, PlanEntry, ServerEvent,
    SubagentActivityStep, SubagentStatus, WorktreeStatus,
};
use zeal_workspace::{diff_stat, find_git};

const MAX_AGENT_PROMPT_BYTES: usize = 4 * 1024;
const MAX_AGENT_SUMMARY_BYTES: usize = 4 * 1024;
const MAX_AGENT_ERROR_BYTES: usize = 1024;
const MAX_AGENT_ACTIVITY_STEPS: usize = 20;

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn sanitize_plan_entries(entries: Vec<PlanEntry>) -> Vec<PlanEntry> {
    entries
        .into_iter()
        .map(|e| PlanEntry {
            content: zeal_protocol::sanitize_single_line_text(&redact_secrets(&e.content)),
            status: e.status,
            active_form: e
                .active_form
                .map(|s| zeal_protocol::sanitize_single_line_text(&redact_secrets(&s)))
                .filter(|s| !s.is_empty()),
        })
        .filter(|e| !e.content.is_empty())
        .collect()
}

/// Request to spawn a delegated child subagent.
#[derive(Debug, Clone)]
pub struct DelegationRequest {
    pub parent_session_id: String,
    pub parent_agent_id: Option<String>,
    pub prompt: String,
    pub backend: BackendKind,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub read_only: bool,
}

/// Result returned to the parent agent once a delegated child exits.
#[derive(Debug, Clone)]
pub struct DelegationResult {
    pub agent_id: String,
    pub summary: String,
    pub worktree_id: Option<String>,
    pub branch: Option<String>,
    pub diff_stat: Option<String>,
}

#[derive(Clone)]
struct ActiveChild {
    agent_id: String,
    parent_agent_id: Option<String>,
    cancel: CancellationToken,
}

type ActiveChildrenMap = HashMap<String, Vec<ActiveChild>>;

/// RAII guard that revokes a child agent's bridge token and removes its
/// cancellation handle as soon as the child turn exits, errors, or is dropped.
struct ChildGuard {
    registry: Arc<CapabilityRegistry>,
    active_children: Arc<Mutex<ActiveChildrenMap>>,
    parent_session_id: String,
    child_agent_id: String,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.registry.revoke(&self.child_agent_id);
        if let Ok(mut map) = self.active_children.lock()
            && let Some(list) = map.get_mut(&self.parent_session_id)
        {
            list.retain(|child| child.agent_id != self.child_agent_id);
            if list.is_empty() {
                map.remove(&self.parent_session_id);
            }
        }
    }
}

/// Coordinates delegated child subagent runs across any registered backend.
pub struct Orchestrator {
    store: Arc<EventStore>,
    backends: Arc<BackendRegistry>,
    registry: Arc<CapabilityRegistry>,
    broker: Option<Arc<PermissionBroker>>,
    child_pid_hook: Option<Arc<std::sync::Mutex<Option<zeal_agents::ChildPidCallback>>>>,
    child_pid_exit_hook: Option<Arc<std::sync::Mutex<Option<zeal_agents::ChildPidCallback>>>>,
    state_dir: PathBuf,
    config: LiveConfig,
    worktree_uses: Arc<WorktreeUses>,
    worktree_locations: Arc<WorktreeLocations>,
    sandbox_network: Arc<SandboxNetwork>,
    write_lock: Arc<tokio::sync::Mutex<()>>,
    tx: broadcast::Sender<EventEnvelope>,
    active_children: Arc<Mutex<ActiveChildrenMap>>,
}

impl Orchestrator {
    /// Creates a new [`Orchestrator`].
    #[must_use]
    pub fn new(
        store: Arc<EventStore>,
        backends: Arc<BackendRegistry>,
        registry: Arc<CapabilityRegistry>,
        state_dir: PathBuf,
        sandbox: SandboxSettings,
        git_binary: Option<PathBuf>,
        tx: broadcast::Sender<EventEnvelope>,
    ) -> Self {
        let config = ZealConfig {
            sandbox,
            checkpoints: CheckpointConfig {
                git_binary,
                ..CheckpointConfig::default()
            },
            ..ZealConfig::default()
        };
        Self {
            store,
            backends,
            registry,
            broker: None,
            child_pid_hook: None,
            child_pid_exit_hook: None,
            sandbox_network: SandboxNetwork::new(state_dir.clone()),
            worktree_locations: Arc::new(WorktreeLocations::new(
                LiveConfig::default(),
                state_dir.clone(),
            )),
            state_dir,
            config: config.into(),
            worktree_uses: Arc::default(),
            write_lock: Arc::default(),
            tx,
            active_children: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Makes the next child use the current state of `config`.
    #[must_use]
    pub fn with_live_config(mut self, config: LiveConfig) -> Self {
        self.worktree_locations = Arc::new(WorktreeLocations::new(
            config.clone(),
            self.state_dir.clone(),
        ));
        self.config = config;
        self
    }

    /// Shares the lock that keeps stored events and what clients get in the same order.
    #[must_use]
    pub(crate) fn with_write_lock(mut self, write_lock: Arc<tokio::sync::Mutex<()>>) -> Self {
        self.write_lock = write_lock;
        self
    }

    /// Shares the list of worktrees in use with the engine that may remove unused ones.
    #[must_use]
    pub(crate) fn with_worktree_uses(mut self, uses: Arc<WorktreeUses>) -> Self {
        self.worktree_uses = uses;
        self
    }

    /// Shares where the engine makes worktrees.
    #[must_use]
    pub(crate) fn with_worktree_locations(mut self, locations: Arc<WorktreeLocations>) -> Self {
        self.worktree_locations = locations;
        self
    }

    /// Shares the proxy of the engine.
    #[must_use]
    pub(crate) fn with_sandbox_network(mut self, network: Arc<SandboxNetwork>) -> Self {
        self.sandbox_network = network;
        self
    }

    /// Attaches a [`PermissionBroker`] used to enforce `child_cap.autonomy_mode`
    /// and protected paths on delegated child tool calls.
    #[must_use]
    pub fn with_broker(mut self, broker: Arc<PermissionBroker>) -> Self {
        self.broker = Some(broker);
        self
    }

    /// Attaches daemon child-PID registration/exit hooks (D18 peer-PID ancestry).
    #[must_use]
    pub fn with_pid_hooks(
        mut self,
        on_spawn: Arc<std::sync::Mutex<Option<zeal_agents::ChildPidCallback>>>,
        on_exit: Arc<std::sync::Mutex<Option<zeal_agents::ChildPidCallback>>>,
    ) -> Self {
        self.child_pid_hook = Some(on_spawn);
        self.child_pid_exit_hook = Some(on_exit);
        self
    }

    /// Cancels all active child subagents owned by `parent_session_id` and
    /// immediately revokes their Internal MCP Bridge tokens.
    pub fn cancel_children(&self, parent_session_id: &str) {
        let children = self
            .active_children
            .lock()
            .ok()
            .and_then(|mut map| map.remove(parent_session_id))
            .unwrap_or_default();
        for child in children {
            child.cancel.cancel();
            self.registry.revoke(&child.agent_id);
        }
    }

    /// Cancels one active child subagent (and any nested descendants) in
    /// `session_id`, leaving the parent turn and sibling subagents running.
    pub fn cancel_agent(&self, session_id: &str, agent_id: &str) -> bool {
        let cancelled = {
            let Ok(mut map) = self.active_children.lock() else {
                return false;
            };
            let Some(list) = map.get_mut(session_id) else {
                return false;
            };
            let mut target_ids = HashSet::new();
            target_ids.insert(agent_id.to_string());
            loop {
                let mut added = false;
                for child in list.iter() {
                    if !target_ids.contains(&child.agent_id)
                        && child
                            .parent_agent_id
                            .as_ref()
                            .is_some_and(|pid| target_ids.contains(pid))
                    {
                        target_ids.insert(child.agent_id.clone());
                        added = true;
                    }
                }
                if !added {
                    break;
                }
            }
            let mut matched = Vec::new();
            let mut remaining = Vec::with_capacity(list.len());
            for child in list.drain(..) {
                if target_ids.contains(&child.agent_id) {
                    matched.push(child);
                } else {
                    remaining.push(child);
                }
            }
            if remaining.is_empty() {
                map.remove(session_id);
            } else {
                *list = remaining;
            }
            matched
        };

        for child in &cancelled {
            child.cancel.cancel();
            self.registry.revoke(&child.agent_id);
        }
        !cancelled.is_empty()
    }

    /// Returns the live cancellation token for an active child subagent, if running.
    #[must_use]
    pub fn child_cancel_token(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Option<CancellationToken> {
        self.active_children
            .lock()
            .ok()?
            .get(session_id)?
            .iter()
            .find(|child| child.agent_id == agent_id)
            .map(|child| child.cancel.clone())
    }

    /// Marks any persisted `running` subagents left behind by a prior daemon
    /// crash/restart as `failed` and records terminal `SubagentUpdated` events.
    pub async fn recover_interrupted(&self) {
        let store = Arc::clone(&self.store);
        let now = now_unix_secs();
        let recovered = match tokio::task::spawn_blocking(move || {
            store.recover_interrupted_agents(now)
        })
        .await
        {
            Ok(Ok(rows)) => rows,
            Ok(Err(err)) => {
                warn!(error = %err, "failed to recover interrupted subagents");
                return;
            }
            Err(err) => {
                warn!(error = %err, "subagent recovery task failed");
                return;
            }
        };
        for rec in recovered {
            self.emit_subagent(&rec).await;
        }
    }

    /// Child subagents that are running, over all sessions.
    pub(crate) fn running_count(&self) -> usize {
        self.active_children
            .lock()
            .map_or(0, |map| map.values().map(Vec::len).sum())
    }

    /// Cancels all active child subagents across every session (used during shutdown).
    pub fn cancel_all(&self) {
        let all: Vec<ActiveChild> = self
            .active_children
            .lock()
            .ok()
            .map(|mut map| map.drain().flat_map(|(_, v)| v).collect())
            .unwrap_or_default();
        for child in all {
            child.cancel.cancel();
            self.registry.revoke(&child.agent_id);
        }
    }

    /// Spawns a delegated child subagent under `parent_cap`.
    ///
    /// - Enforces monotonic privilege attenuation FIRST (`CapabilityRegistry::attenuate`).
    /// - Read-only children share `parent_cap.workspace_root` (`worktree_id = None`).
    /// - Writing children receive an isolated Git worktree (`WorktreeManager`) linked
    ///   to `parent_session_id` so changes never touch the primary checkout directly.
    /// - Issues a scoped 256-bit `BridgeToken` revoked immediately on exit via RAII.
    /// - Propagates cancellation via `parent_cancel.child_token()`.
    pub async fn spawn_child(
        &self,
        req: DelegationRequest,
        parent_cap: &AgentCapability,
        bridge_url: Option<String>,
        parent_cancel: &CancellationToken,
    ) -> Result<DelegationResult, CoreError> {
        if parent_cancel.is_cancelled() {
            return Err(CoreError::Internal("parent turn cancelled".to_string()));
        }
        let _root_use = self.use_root(&parent_cap.workspace_root).await?;
        let requested_mode = if req.read_only {
            AutonomyMode::Plan
        } else if parent_cap.autonomy_mode == AutonomyMode::Plan {
            // Force attenuation rejection when a Plan parent asks for a writing child.
            AutonomyMode::Supervised
        } else {
            parent_cap.autonomy_mode
        };

        let child_agent_id = format!("ag-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let mut child_cap = CapabilityRegistry::attenuate(
            parent_cap,
            child_agent_id.clone(),
            None,
            requested_mode,
            &parent_cap.enabled_plugins,
        )?;

        let store_trust = Arc::clone(&self.store);
        let ws_trust_root = parent_cap.workspace_root.to_string_lossy().into_owned();
        let trust = tokio::task::spawn_blocking(move || {
            WorkspaceTrust::evaluate(&store_trust, &ws_trust_root)
        })
        .await
        .map_err(|err| CoreError::Internal(format!("trust eval failed: {err}")))?;

        // Stored with the agent, so that a follow-up reaches the same one also if the
        // default changes.
        let acp_agent = (req.backend == BackendKind::Acp).then(|| {
            req.acp_agent
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| self.config.current().acp.default_agent.clone())
        });
        if let Some(off) = self.config.current().off_provider(
            req.backend,
            req.model.as_deref(),
            acp_agent.as_deref(),
        ) {
            return Err(CoreError::InvalidData(off.off_reason()));
        }
        // A subagent on the chat's own agent stays on the chat's account.
        let store_session = Arc::clone(&self.store);
        let parent_sid = req.parent_session_id.clone();
        let session = tokio::task::spawn_blocking(move || store_session.get_session(&parent_sid))
            .await
            .map_err(|err| CoreError::Internal(format!("load session failed: {err}")))??;
        let account = session
            .account
            .filter(|_| session.active_backend == req.backend);
        let backend = self
            .account_backend(
                self.resolve_backend(req.backend, acp_agent.as_deref(), &trust)?,
                account.clone(),
                &parent_cap.workspace_root,
            )
            .await?;

        // Writers get an isolated worktree; readers share the workspace.
        let mut worktree_use = None;
        let (work_dir, worktree_id, branch, base_oid) = if req.read_only {
            (parent_cap.workspace_root.clone(), None, None, None)
        } else {
            let root = parent_cap.workspace_root.clone();
            let git_bin = self.config.current().checkpoints.git_binary.clone();
            let session_short = short_ident(&req.parent_session_id, "sub");
            let wt_id = format!("sub-{}", &Uuid::new_v4().simple().to_string()[..8]);
            worktree_use = self.worktree_uses.acquire(&wt_id);
            let locations = Arc::clone(&self.worktree_locations);
            let info = tokio::task::spawn_blocking(move || {
                let git = find_git(git_bin.as_deref(), &root)
                    .map_err(|err| CoreError::Internal(err.to_string()))?;
                locations
                    .create(git, &root, &session_short, &wt_id, None)
                    .map(|(info, _)| info)
                    .map_err(CoreError::Internal)
            })
            .await
            .map_err(|err| CoreError::Internal(format!("worktree task failed: {err}")))??;

            let wt_record = WorktreeRecord {
                id: info.id.clone(),
                session_id: req.parent_session_id.clone(),
                path: info.path.to_string_lossy().into_owned(),
                branch: info.branch.clone(),
                base_oid: info.base_oid.clone(),
                status: WorktreeStatus::Active,
                created_at: now_unix_secs(),
            };
            let store = Arc::clone(&self.store);
            tokio::task::spawn_blocking(move || store.insert_worktree(&wt_record))
                .await
                .map_err(|err| CoreError::Internal(format!("persist worktree failed: {err}")))??;

            child_cap.worktree_path = Some(info.path.clone());
            (
                info.path,
                Some(info.id),
                Some(info.branch),
                Some(info.base_oid),
            )
        };

        let stored_prompt =
            truncate_utf8_bytes(&redact_secrets(req.prompt.trim()), MAX_AGENT_PROMPT_BYTES);
        let agent_record = AgentRecord {
            id: child_agent_id.clone(),
            session_id: req.parent_session_id.clone(),
            parent_agent_id: req.parent_agent_id.clone(),
            backend: req.backend,
            model: req.model,
            acp_agent,
            account,
            external_session_id: None,
            worktree_id: worktree_id.clone(),
            worktree_path: worktree_id
                .as_ref()
                .map(|_| work_dir.to_string_lossy().into_owned()),
            branch_name: branch.clone(),
            autonomy_mode: child_cap.autonomy_mode,
            status: SubagentStatus::Running,
            prompt: stored_prompt,
            summary: None,
            error: None,
            diff_stat: None,
            plan: Vec::new(),
            recent_activity: Vec::new(),
            rate_limited_until: None,
            created_at: now_unix_secs(),
            finished_at: None,
        };
        let store_ins = Arc::clone(&self.store);
        let rec_clone = agent_record.clone();
        tokio::task::spawn_blocking(move || store_ins.insert_agent(&rec_clone))
            .await
            .map_err(|err| CoreError::Internal(format!("persist agent failed: {err}")))??;

        activity::record(
            &self.store,
            &req.parent_session_id,
            ActivityKind::SubagentCall,
            req.backend.as_str(),
            req.backend,
        )
        .await;

        self.run_child_turn(
            agent_record,
            child_cap,
            backend,
            work_dir,
            req.prompt,
            req.read_only,
            base_oid.is_some(),
            trust,
            bridge_url,
            parent_cancel,
            worktree_use,
        )
        .await
    }

    /// Sends a follow-up message to an existing child subagent owned by
    /// `parent_cap.session_id`, reusing its worktree and `external_session_id`
    /// under monotonic capability attenuation (D18).
    pub async fn message_child(
        &self,
        agent_id: &str,
        message: &str,
        parent_cap: &AgentCapability,
        bridge_url: Option<String>,
        parent_cancel: &CancellationToken,
    ) -> Result<DelegationResult, CoreError> {
        if parent_cancel.is_cancelled() {
            return Err(CoreError::Internal("parent turn cancelled".to_string()));
        }
        let _root_use = self.use_root(&parent_cap.workspace_root).await?;
        let store = Arc::clone(&self.store);
        let aid = agent_id.to_string();
        let agent = tokio::task::spawn_blocking(move || store.get_agent(&aid))
            .await
            .map_err(|err| CoreError::Internal(format!("load agent failed: {err}")))??;
        if agent.session_id != parent_cap.session_id {
            return Err(CoreError::InvalidData(format!(
                "agent '{agent_id}' does not belong to session '{}'",
                parent_cap.session_id
            )));
        }
        let worktree_use = match agent.worktree_id.as_deref() {
            Some(id) => Some(self.worktree_uses.acquire(id).ok_or_else(|| {
                CoreError::InvalidData(format!(
                    "the worktree of agent '{agent_id}' is being removed"
                ))
            })?),
            None => None,
        };
        let worktree_path = agent.worktree_path.as_ref().map(PathBuf::from);
        if worktree_path.as_ref().is_some_and(|path| !path.is_dir()) {
            return Err(CoreError::InvalidData(format!(
                "the worktree of agent '{agent_id}' was removed"
            )));
        }
        if let Some(path) = &worktree_path {
            verify_worktree_path(path, &parent_cap.workspace_root)
                .map_err(CoreError::InvalidData)?;
        }
        let child_cap = CapabilityRegistry::attenuate(
            parent_cap,
            agent.id.clone(),
            worktree_path.clone(),
            agent.autonomy_mode,
            &parent_cap.enabled_plugins,
        )?;
        let store_trust = Arc::clone(&self.store);
        let ws_trust_root = parent_cap.workspace_root.to_string_lossy().into_owned();
        let trust = tokio::task::spawn_blocking(move || {
            WorkspaceTrust::evaluate(&store_trust, &ws_trust_root)
        })
        .await
        .map_err(|err| CoreError::Internal(format!("trust eval failed: {err}")))?;
        let backend = self
            .account_backend(
                self.resolve_backend(agent.backend, agent.acp_agent.as_deref(), &trust)?,
                agent.account.clone(),
                &parent_cap.workspace_root,
            )
            .await?;
        let work_dir = worktree_path.unwrap_or_else(|| parent_cap.workspace_root.clone());
        let read_only = agent.autonomy_mode == AutonomyMode::Plan;
        let has_worktree = agent.worktree_id.is_some();

        let mut agent = agent;
        let sanitized_followup =
            truncate_utf8_bytes(&redact_secrets(message.trim()), MAX_AGENT_PROMPT_BYTES);
        if !sanitized_followup.is_empty() {
            agent.prompt = sanitized_followup;
        }
        agent.status = SubagentStatus::Running;
        agent.error = None;
        agent.finished_at = None;
        let store_restart = Arc::clone(&self.store);
        let aid_restart = agent.id.clone();
        let prompt_restart = agent.prompt.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store_restart.restart_agent_for_message(&aid_restart, &prompt_restart)
        })
        .await;

        self.run_child_turn(
            agent,
            child_cap,
            backend,
            work_dir,
            message.to_string(),
            read_only,
            has_worktree,
            trust,
            bridge_url,
            parent_cancel,
            worktree_use,
        )
        .await
    }

    /// Keeps the worktree that holds `root`, if any, for as long as the result lives.
    async fn use_root(&self, root: &Path) -> Result<RootUse, CoreError> {
        let uses = Arc::clone(&self.worktree_uses);
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || uses.acquire_root(&root))
            .await
            .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))?
            .map_err(CoreError::InvalidData)
    }

    /// The backend that runs as `account`, or why it cannot. Never another account.
    pub(crate) async fn account_backend(
        &self,
        backend: Arc<dyn AgentBackend>,
        account: Option<String>,
        workspace_root: &Path,
    ) -> Result<Arc<dyn AgentBackend>, CoreError> {
        let config = self.config.current();
        let store = Arc::clone(&self.store);
        let state_dir = self.state_dir.clone();
        let config_dir = self.worktree_locations.config_dir();
        let root = workspace_root.to_path_buf();
        tokio::task::spawn_blocking(move || {
            account_backend(
                backend,
                account.as_deref(),
                &config,
                &store,
                &state_dir,
                config_dir.as_deref(),
                &root,
            )
        })
        .await
        .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))?
        .map_err(CoreError::InvalidData)
    }

    fn resolve_backend(
        &self,
        kind: BackendKind,
        acp_agent: Option<&str>,
        trust: &WorkspaceTrust,
    ) -> Result<Arc<dyn AgentBackend>, CoreError> {
        if kind == BackendKind::Acp {
            let config = self.config.current();
            let name = acp_agent
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(config.acp.default_agent.as_str());
            let cfg = resolve_acp_agent_config(&config.acp, name, trust)
                .map_err(CoreError::InvalidData)?;
            return Ok(Arc::new(AcpBackend::new(cfg)));
        }
        self.backends.get(kind).ok_or_else(|| {
            CoreError::InvalidData(format!("backend '{}' is not registered", kind.as_str()))
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_child_turn(
        &self,
        mut agent_record: AgentRecord,
        child_cap: AgentCapability,
        backend: Arc<dyn AgentBackend>,
        work_dir: PathBuf,
        prompt: String,
        read_only: bool,
        compute_diff_stat: bool,
        trust: WorkspaceTrust,
        bridge_url: Option<String>,
        parent_cancel: &CancellationToken,
        _worktree_use: Option<WorktreeUse>,
    ) -> Result<DelegationResult, CoreError> {
        let child_agent_id = agent_record.id.clone();
        let session_id = agent_record.session_id.clone();
        let worktree_id = agent_record.worktree_id.clone();
        let branch = agent_record.branch_name.clone();
        let backend_kind = agent_record.backend;

        let token = self.registry.issue(child_cap.clone());
        let child_cancel = parent_cancel.child_token();
        if let Ok(mut map) = self.active_children.lock() {
            if parent_cancel.is_cancelled() {
                self.registry.revoke(&child_agent_id);
                return Err(CoreError::Internal("parent turn cancelled".to_string()));
            }
            map.entry(session_id.clone())
                .or_default()
                .push(ActiveChild {
                    agent_id: child_agent_id.clone(),
                    parent_agent_id: agent_record.parent_agent_id.clone(),
                    cancel: child_cancel.clone(),
                });
        }
        let _guard = ChildGuard {
            registry: Arc::clone(&self.registry),
            active_children: Arc::clone(&self.active_children),
            parent_session_id: session_id.clone(),
            child_agent_id: child_agent_id.clone(),
        };

        agent_record.status = SubagentStatus::Running;
        let store_run = Arc::clone(&self.store);
        let aid_run = child_agent_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store_run.update_agent_status(&aid_run, SubagentStatus::Running)
        })
        .await;
        self.emit_subagent(&agent_record).await;

        let config = self.config.current();
        let mut sandbox_policy = build_child_sandbox_policy(
            &config.sandbox,
            backend_kind,
            &work_dir,
            &self.state_dir,
            &child_agent_id,
            read_only,
        );
        apply_account(
            &mut sandbox_policy,
            &config.accounts,
            agent_record.account.as_deref(),
        );
        let bridge_url =
            self.sandbox_network
                .apply_for_agent(&config.sandbox, bridge_url, &mut sandbox_policy);
        let bridge_endpoint = bridge_url.map(|url| BridgeEndpointConfig {
            url,
            bearer_token: token.as_str().to_string(),
        });

        let effective_mode = trust.policy.overlay.clamp(child_cap.autonomy_mode);
        let protected_globs: Vec<String> = match self.broker {
            Some(ref broker) => broker.protected_globs(&trust.policy.overlay),
            None => trust.policy.overlay.extra_protected_globs.clone(),
        };

        let spawned_pids: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let on_spawn: Option<zeal_agents::ChildPidCallback> =
            self.child_pid_hook.as_ref().map(|hook_slot| {
                let slot = Arc::clone(hook_slot);
                let recorded = Arc::clone(&spawned_pids);
                Arc::new(move |pid| {
                    if let Ok(mut list) = recorded.lock() {
                        list.push(pid);
                    }
                    if let Some(cb) = slot.lock().ok().and_then(|s| s.clone()) {
                        cb(pid);
                    }
                }) as zeal_agents::ChildPidCallback
            });

        let turn_req = BackendTurnRequest {
            session_id: session_id.clone(),
            workspace_root: work_dir.clone(),
            prompt,
            external_session_id: agent_record.external_session_id.clone(),
            model: agent_record.model.clone(),
            effort: None,
            project_config_trusted: false,
            after_tool: None,
            sandbox_policy: Some(sandbox_policy),
            protected_globs,
            turn_seq: 0,
            allow_auto_compact: false,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint,
        };

        let on_permission = Permissions {
            store: self.store.clone(),
            broker: self.broker.clone(),
            mode: effective_mode,
            policy: trust.policy.clone(),
            session_id: session_id.clone(),
            backend: backend_kind,
            role: Role::Child(child_agent_id.clone()),
            root: work_dir.clone(),
            cancel: child_cancel.clone(),
            on_spawn: on_spawn.clone(),
        }
        .callback();

        let (ev_tx, mut ev_rx) = mpsc::channel::<BackendEvent>(128);
        let store_ext = Arc::clone(&self.store);
        let write_lock_ext = Arc::clone(&self.write_lock);
        let tx_ext = self.tx.clone();
        let aid_ext = child_agent_id.clone();
        let sid_act = session_id.clone();
        let mut live_record = agent_record.clone();
        let (completed_tx, completed_rx) = oneshot::channel();
        let ledger = Ledger {
            store: Arc::clone(&self.store),
            session_id: session_id.clone(),
            backend: backend_kind,
            model: agent_record.model.clone(),
            default_model: config.llm.default_model.clone(),
        };
        let collect = tokio::spawn(async move {
            let mut text = String::new();
            let mut usage = TurnUsage::default();
            let mut activity_by_call: Vec<(String, SubagentActivityStep)> = live_record
                .recent_activity
                .iter()
                .enumerate()
                .map(|(i, s)| (format!("prior-{i}"), s.clone()))
                .collect();
            let mut plan = live_record.plan.clone();
            while let Some(ev) = ev_rx.recv().await {
                activity::record_event(&store_ext, &sid_act, backend_kind, &ev).await;
                add_usage(&mut usage, &ev);
                let mut progress_changed = false;
                match ev {
                    BackendEvent::TokenDelta(delta) => text.push_str(&delta),
                    BackendEvent::ExternalSessionId(ext_id) if !ext_id.is_empty() => {
                        let s = Arc::clone(&store_ext);
                        let a = aid_ext.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            s.update_agent_external_session(&a, &ext_id)
                        })
                        .await;
                    }
                    BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name,
                        input_summary,
                        ..
                    } => {
                        let summary = zeal_protocol::sanitize_single_line_text(&redact_secrets(
                            &input_summary,
                        ));
                        let step = SubagentActivityStep {
                            tool_name,
                            summary,
                            completed: false,
                            is_error: false,
                        };
                        if let Some((_, existing)) =
                            activity_by_call.iter_mut().find(|(id, _)| id == &call_id)
                        {
                            *existing = step;
                        } else {
                            activity_by_call.push((call_id, step));
                            if activity_by_call.len() > MAX_AGENT_ACTIVITY_STEPS {
                                let overflow = activity_by_call.len() - MAX_AGENT_ACTIVITY_STEPS;
                                activity_by_call.drain(0..overflow);
                            }
                        }
                    }
                    BackendEvent::ToolCallCompleted {
                        call_id,
                        is_error,
                        summary,
                        ..
                    } => {
                        let clean_summary =
                            zeal_protocol::sanitize_single_line_text(&redact_secrets(&summary));
                        if let Some((_, existing)) =
                            activity_by_call.iter_mut().find(|(id, _)| id == &call_id)
                        {
                            existing.completed = true;
                            existing.is_error = is_error;
                            if !clean_summary.is_empty() {
                                existing.summary = clean_summary;
                            }
                        } else {
                            activity_by_call.push((
                                call_id,
                                SubagentActivityStep {
                                    tool_name: "tool".to_string(),
                                    summary: clean_summary,
                                    completed: true,
                                    is_error,
                                },
                            ));
                            if activity_by_call.len() > MAX_AGENT_ACTIVITY_STEPS {
                                let overflow = activity_by_call.len() - MAX_AGENT_ACTIVITY_STEPS;
                                activity_by_call.drain(0..overflow);
                            }
                        }
                        progress_changed = true;
                    }
                    BackendEvent::PlanUpdated { entries, .. } => {
                        let clean = sanitize_plan_entries(entries);
                        if !clean.is_empty() {
                            plan = clean;
                            progress_changed = true;
                        }
                    }
                    _ => {}
                }
                if progress_changed {
                    let steps: Vec<SubagentActivityStep> =
                        activity_by_call.iter().map(|(_, s)| s.clone()).collect();
                    live_record.plan = plan.clone();
                    live_record.recent_activity = steps.clone();
                    let s = Arc::clone(&store_ext);
                    let a = aid_ext.clone();
                    let p = plan.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        s.update_agent_progress(&a, &p, &steps)
                    })
                    .await;
                    let _ = persist_and_broadcast(
                        &store_ext,
                        &write_lock_ext,
                        &tx_ext,
                        &live_record.session_id,
                        ServerEvent::SubagentUpdated {
                            agent: live_record.to_summary(),
                        },
                    )
                    .await;
                }
            }
            ledger.record(usage, completed_rx).await;
            let steps: Vec<SubagentActivityStep> =
                activity_by_call.into_iter().map(|(_, s)| s).collect();
            (text, plan, steps)
        });

        let run_res = match self.backends.use_cli(backend_kind, &child_cancel).await {
            Ok(_cli) => {
                backend
                    .run_turn(
                        turn_req,
                        ev_tx,
                        on_permission,
                        on_spawn,
                        child_cancel.clone(),
                    )
                    .await
            }
            Err(error) => {
                // Ends the collector, which reads until the sender is gone.
                drop(ev_tx);
                Err(error)
            }
        };
        if let Some(exit_slot) = self.child_pid_exit_hook.as_ref()
            && let Some(exit_cb) = exit_slot.lock().ok().and_then(|s| s.clone())
            && let Ok(pids) = spawned_pids.lock()
        {
            for pid in pids.iter().copied() {
                exit_cb(pid);
            }
        }
        let _ = completed_tx.send(run_res.is_ok());
        let (summary_raw, final_plan, final_activity) = collect.await.unwrap_or_default();
        let summary = redact_secrets(summary_raw.trim());
        let stored_summary =
            (!summary.is_empty()).then(|| truncate_utf8_bytes(&summary, MAX_AGENT_SUMMARY_BYTES));

        let (final_status, stored_error, stored_diff_stat, result) = match run_res {
            Ok(()) => {
                let stat = if compute_diff_stat && work_dir.is_dir() {
                    let wt = work_dir.clone();
                    let git_bin = self.config.current().checkpoints.git_binary.clone();
                    tokio::task::spawn_blocking(move || {
                        let git = find_git(git_bin.as_deref(), &wt).ok()?;
                        diff_stat(&git, &wt).ok()
                    })
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                } else {
                    None
                };
                (
                    SubagentStatus::Completed,
                    None,
                    stat.clone(),
                    Ok(DelegationResult {
                        agent_id: child_agent_id.clone(),
                        summary,
                        worktree_id,
                        branch,
                        diff_stat: stat,
                    }),
                )
            }
            Err(err)
                if child_cancel.is_cancelled()
                    || matches!(err, zeal_agents::AgentError::Cancelled) =>
            {
                (
                    SubagentStatus::Cancelled,
                    None,
                    None,
                    Err(CoreError::Internal("child agent cancelled".to_string())),
                )
            }
            Err(err) => {
                warn!(agent_id = %child_agent_id, error = %err, "delegated child failed");
                let err_msg =
                    truncate_utf8_bytes(&redact_secrets(&err.to_string()), MAX_AGENT_ERROR_BYTES);
                (
                    SubagentStatus::Failed,
                    Some(err_msg),
                    None,
                    Err(CoreError::Internal(err.to_string())),
                )
            }
        };

        let finished_at = now_unix_secs();
        agent_record.status = final_status;
        agent_record.summary = stored_summary.clone();
        agent_record.error = stored_error.clone();
        agent_record.diff_stat = stored_diff_stat.clone();
        agent_record.plan = final_plan.clone();
        agent_record.recent_activity = final_activity.clone();
        agent_record.finished_at = Some(finished_at);

        let store_upd = Arc::clone(&self.store);
        let aid = child_agent_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store_upd.finish_agent(
                &aid,
                final_status,
                stored_summary.as_deref(),
                stored_error.as_deref(),
                stored_diff_stat.as_deref(),
                &final_plan,
                &final_activity,
                finished_at,
            )
        })
        .await;
        self.emit_subagent(&agent_record).await;

        result
    }

    async fn emit_subagent(&self, rec: &AgentRecord) {
        let event = ServerEvent::SubagentUpdated {
            agent: rec.to_summary(),
        };
        let sent = persist_and_broadcast(
            &self.store,
            &self.write_lock,
            &self.tx,
            &rec.session_id,
            event,
        )
        .await;
        if let Err(err) = sent {
            warn!(agent_id = %rec.id, error = %err, "failed to persist a subagent update");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn subagent_updates_are_sent_in_the_order_of_their_sequence_numbers() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let store = Arc::new(EventStore::open(&dir.path().join("zeal.db")).expect("store"));
        let session_id = store.create_session("repo", None).expect("session").id;
        let (tx, mut rx) = broadcast::channel(256);
        let write_lock = Arc::new(tokio::sync::Mutex::new(()));
        let orchestrator = Arc::new(
            Orchestrator::new(
                Arc::clone(&store),
                Arc::new(BackendRegistry::new()),
                Arc::new(CapabilityRegistry::new()),
                dir.path().to_path_buf(),
                SandboxSettings::default(),
                None,
                tx.clone(),
            )
            .with_write_lock(Arc::clone(&write_lock)),
        );
        let agent = AgentRecord {
            account: None,
            id: "ag-1".to_string(),
            session_id: session_id.clone(),
            parent_agent_id: None,
            backend: BackendKind::Echo,
            model: None,
            acp_agent: None,
            external_session_id: None,
            worktree_id: None,
            worktree_path: None,
            branch_name: None,
            autonomy_mode: AutonomyMode::Plan,
            status: SubagentStatus::Running,
            prompt: "test task".to_string(),
            summary: None,
            error: None,
            diff_stat: None,
            plan: Vec::new(),
            recent_activity: Vec::new(),
            rate_limited_until: None,
            created_at: 1,
            finished_at: None,
        };

        let mut writers = tokio::task::JoinSet::new();
        for _ in 0..50 {
            let (orchestrator, agent) = (Arc::clone(&orchestrator), agent.clone());
            writers.spawn(async move { orchestrator.emit_subagent(&agent).await });
            let (store, lock, tx) = (Arc::clone(&store), Arc::clone(&write_lock), tx.clone());
            let sid = session_id.clone();
            writers.spawn(async move {
                persist_and_broadcast(&store, &lock, &tx, &sid, ServerEvent::TurnCompleted)
                    .await
                    .expect("persist");
            });
        }
        while let Some(done) = writers.join_next().await {
            done.expect("writer");
        }
        let sent: Vec<u64> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|envelope| envelope.seq)
            .collect();
        assert_eq!(sent, (1..=100).collect::<Vec<u64>>());
    }
}
