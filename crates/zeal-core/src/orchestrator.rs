//! Hierarchical parent-to-child subagent delegation with worktree isolation,
//! monotonic capability attenuation, and immediate cancel/token revocation (D18, D20).

use crate::CoreError;
use crate::bridge::{AgentCapability, CapabilityRegistry};
use crate::config::SandboxSettings;
use crate::engine::BackendRegistry;
use crate::permissions::{
    BrokerVerdict, PermissionBroker, ToolActionKind, ToolPermissionRequest, redact_secrets,
};
use crate::store::{AgentRecord, EventStore, WorktreeRecord, now_unix_secs};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;
use zeal_agents::{
    BackendEvent, BackendPermissionQuery, BackendPermissionReply, BackendTurnRequest,
    BridgeEndpointConfig, PermissionCallback,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, EventEnvelope, SandboxMode, ServerEvent, SubagentSummary,
    WorktreeStatus,
};
use zeal_sandbox::SandboxPolicy;
use zeal_workspace::{WorktreeManager, diff_stat, find_git};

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

type ActiveChildrenMap = HashMap<String, Vec<(String, CancellationToken)>>;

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
            list.retain(|(id, _)| id != &self.child_agent_id);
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
    state_dir: PathBuf,
    sandbox: SandboxSettings,
    git_binary: Option<PathBuf>,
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
        Self {
            store,
            backends,
            registry,
            broker: None,
            state_dir,
            sandbox,
            git_binary,
            tx,
            active_children: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Attaches a [`PermissionBroker`] used to enforce `child_cap.autonomy_mode`
    /// and protected paths on delegated child tool calls.
    #[must_use]
    pub fn with_broker(mut self, broker: Arc<PermissionBroker>) -> Self {
        self.broker = Some(broker);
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
        for (agent_id, token) in children {
            token.cancel();
            self.registry.revoke(&agent_id);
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

        let backend = self.backends.get(req.backend).ok_or_else(|| {
            CoreError::InvalidData(format!(
                "backend '{}' is not registered",
                req.backend.as_str()
            ))
        })?;

        // Writers get an isolated worktree under `.zeal/worktrees/`; readers share the workspace.
        let (work_dir, worktree_id, branch, base_oid) = if req.read_only {
            (parent_cap.workspace_root.clone(), None, None, None)
        } else {
            let root = parent_cap.workspace_root.clone();
            let git_bin = self.git_binary.clone();
            let session_short = short_id(&req.parent_session_id);
            let wt_id = format!("sub-{}", &Uuid::new_v4().simple().to_string()[..8]);
            let info = tokio::task::spawn_blocking(move || {
                let git = find_git(git_bin.as_deref(), &root)
                    .map_err(|err| CoreError::Internal(err.to_string()))?;
                let mgr = WorktreeManager::new(git, root)
                    .map_err(|err| CoreError::Internal(err.to_string()))?;
                mgr.create(&session_short, &wt_id)
                    .map_err(|err| CoreError::Internal(err.to_string()))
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

        let token = self.registry.issue(child_cap.clone());
        let child_cancel = parent_cancel.child_token();
        if let Ok(mut map) = self.active_children.lock() {
            map.entry(req.parent_session_id.clone())
                .or_default()
                .push((child_agent_id.clone(), child_cancel.clone()));
        }
        let _guard = ChildGuard {
            registry: Arc::clone(&self.registry),
            active_children: Arc::clone(&self.active_children),
            parent_session_id: req.parent_session_id.clone(),
            child_agent_id: child_agent_id.clone(),
        };

        let agent_record = AgentRecord {
            id: child_agent_id.clone(),
            session_id: req.parent_session_id.clone(),
            parent_agent_id: req.parent_agent_id.clone(),
            backend: req.backend,
            external_session_id: None,
            worktree_id: worktree_id.clone(),
            worktree_path: worktree_id
                .as_ref()
                .map(|_| work_dir.to_string_lossy().into_owned()),
            branch_name: branch.clone(),
            autonomy_mode: child_cap.autonomy_mode,
            status: "running".to_string(),
            rate_limited_until: None,
            created_at: now_unix_secs(),
        };
        let store_ins = Arc::clone(&self.store);
        let rec_clone = agent_record.clone();
        tokio::task::spawn_blocking(move || store_ins.insert_agent(&rec_clone))
            .await
            .map_err(|err| CoreError::Internal(format!("persist agent failed: {err}")))??;

        self.emit_subagent(&agent_record, "running").await;

        let sandbox_policy = build_child_sandbox_policy(
            &self.sandbox,
            &work_dir,
            &self.state_dir,
            &child_agent_id,
            req.read_only,
        );
        let bridge_endpoint = bridge_url.map(|url| BridgeEndpointConfig {
            url,
            bearer_token: token.as_str().to_string(),
        });

        let turn_req = BackendTurnRequest {
            session_id: req.parent_session_id.clone(),
            workspace_root: work_dir.clone(),
            prompt: req.prompt,
            external_session_id: None,
            model: req.model,
            effort: None,
            project_config_trusted: false,
            after_tool: None,
            sandbox_policy: Some(sandbox_policy),
            protected_globs: Vec::new(),
            turn_seq: 0,
            allow_auto_compact: false,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint,
        };

        let on_permission = build_child_permission_callback(
            self.broker.clone(),
            child_cap.autonomy_mode,
            req.parent_session_id.clone(),
            child_agent_id.clone(),
            req.backend.as_str().to_string(),
            work_dir.clone(),
        );

        let (ev_tx, mut ev_rx) = mpsc::channel::<BackendEvent>(128);
        let collect = tokio::spawn(async move {
            let mut text = String::new();
            while let Some(ev) = ev_rx.recv().await {
                if let BackendEvent::TokenDelta(delta) = ev {
                    text.push_str(&delta);
                }
            }
            text
        });

        let run_res = backend
            .run_turn(turn_req, ev_tx, on_permission, None, child_cancel.clone())
            .await;
        let summary_raw = collect.await.unwrap_or_default();
        let summary = redact_secrets(summary_raw.trim());

        let (final_status, result) = match run_res {
            Ok(()) => {
                let stat = if let (Some(_base), true) = (base_oid, work_dir.is_dir()) {
                    let wt = work_dir.clone();
                    let git_bin = self.git_binary.clone();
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
                    "completed",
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
                    "cancelled",
                    Err(CoreError::Internal("child agent cancelled".to_string())),
                )
            }
            Err(err) => {
                warn!(agent_id = %child_agent_id, error = %err, "delegated child failed");
                ("failed", Err(CoreError::Internal(err.to_string())))
            }
        };

        let store_upd = Arc::clone(&self.store);
        let aid = child_agent_id.clone();
        let st = final_status.to_string();
        let _ = tokio::task::spawn_blocking(move || store_upd.update_agent_status(&aid, &st)).await;
        self.emit_subagent(&agent_record, final_status).await;

        result
    }

    async fn emit_subagent(&self, rec: &AgentRecord, status: &str) {
        let event = ServerEvent::SubagentUpdated {
            agent: SubagentSummary {
                agent_id: rec.id.clone(),
                parent_agent_id: rec.parent_agent_id.clone(),
                session_id: rec.session_id.clone(),
                backend: rec.backend,
                worktree_id: rec.worktree_id.clone(),
                branch: rec.branch_name.clone(),
                autonomy_mode: rec.autonomy_mode,
                status: status.to_string(),
            },
        };
        let store = Arc::clone(&self.store);
        let sid = rec.session_id.clone();
        if let Ok(Ok(env)) =
            tokio::task::spawn_blocking(move || store.append_event(&sid, None, &event)).await
        {
            let _ = self.tx.send(env);
        }
    }
}

fn short_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(12)
        .collect();
    if cleaned.is_empty() {
        "sub".to_string()
    } else {
        cleaned
    }
}

fn build_child_sandbox_policy(
    settings: &SandboxSettings,
    work_dir: &Path,
    state_dir: &Path,
    child_agent_id: &str,
    read_only: bool,
) -> SandboxPolicy {
    let mode = if read_only && zeal_sandbox::SandboxRunner::capabilities().fs_write_isolation {
        SandboxMode::ReadOnly
    } else if settings.mode == SandboxMode::Off {
        SandboxMode::WorkspaceWrite
    } else {
        settings.mode
    };
    let mut denied_read_paths = vec![state_dir.to_path_buf()];
    if let Some(home) = dirs::home_dir() {
        for rel in [".ssh", ".aws", ".gnupg"] {
            denied_read_paths.push(home.join(rel));
        }
    }
    SandboxPolicy {
        mode,
        workspace_root: work_dir.to_path_buf(),
        temp_dir: state_dir.join("sandbox-tmp").join(child_agent_id),
        extra_writable_roots: settings.extra_writable_roots.clone(),
        denied_read_paths,
        allow_network: settings.allow_network,
        max_memory_bytes: settings
            .max_memory_mb
            .map(|mb| mb.saturating_mul(1024 * 1024)),
        max_processes: settings.max_processes,
    }
}

fn build_child_permission_callback(
    broker: Option<Arc<PermissionBroker>>,
    autonomy_mode: AutonomyMode,
    session_id: String,
    agent_id: String,
    backend_name: String,
    work_dir: PathBuf,
) -> PermissionCallback {
    Arc::new(move |query: BackendPermissionQuery| {
        let broker = broker.clone();
        let session_id = session_id.clone();
        let agent_id = agent_id.clone();
        let backend_name = backend_name.clone();
        let work_dir = work_dir.clone();
        Box::pin(async move {
            let Some(broker) = broker else {
                // Fail closed when no broker is wired.
                return BackendPermissionReply::Deny {
                    message: "no permission broker configured for delegated child".to_string(),
                };
            };
            let (action, target_paths, command) =
                classify_child_tool(&query.tool_name, &query.input);
            let req = ToolPermissionRequest {
                session_id,
                agent_id: Some(agent_id),
                backend: backend_name,
                tool_name: query.tool_name,
                action,
                target_paths,
                command,
                raw_args_json: query.input.to_string(),
            };
            match broker.evaluate(autonomy_mode, &work_dir, &req) {
                BrokerVerdict::Allow { .. } => BackendPermissionReply::Allow {
                    updated_input: Some(query.input),
                },
                BrokerVerdict::Deny { reason, .. } => {
                    BackendPermissionReply::Deny { message: reason }
                }
                BrokerVerdict::Ask { summary, .. } => BackendPermissionReply::Deny {
                    message: format!("unattended child requires approval: {summary}"),
                },
            }
        })
    })
}

fn classify_child_tool(
    tool_name: &str,
    input: &serde_json::Value,
) -> (ToolActionKind, Vec<PathBuf>, Option<String>) {
    let lower = tool_name.to_ascii_lowercase();
    let mut paths = Vec::new();
    for key in ["path", "file_path", "filePath", "target_path"] {
        if let Some(p) = input.get(key).and_then(serde_json::Value::as_str) {
            paths.push(PathBuf::from(p));
        }
    }
    let action = if lower.contains("read") || lower == "list_files" || lower == "ast_outline" {
        ToolActionKind::Read
    } else if lower.contains("search") || lower == "grep" || lower == "glob" {
        ToolActionKind::Search
    } else if lower.contains("write") || lower.contains("edit") || lower.contains("patch") {
        ToolActionKind::Edit
    } else if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") {
        ToolActionKind::Shell
    } else {
        ToolActionKind::External
    };
    let command = input
        .get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    (action, paths, command)
}
