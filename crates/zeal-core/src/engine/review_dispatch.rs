//! Cross-agent review and `pre_merge` hook gate wiring on [`CoreEngine`].

use super::{CommandOutcome, CoreEngine, blocking};
use crate::CoreError;
use crate::bridge::{AgentCapability, DEFAULT_MAX_DELEGATION_DEPTH};
use crate::hooks::{HookContext, HookSet, run_hook};
use crate::permissions::{BrokerVerdict, ToolActionKind, ToolPermissionRequest, redact_secrets};
use crate::review::{
    MAX_REVIEW_DIFF_BYTES, build_address_findings_prompt, build_review_prompt,
    parse_review_findings, render_unified_diff_for_review, select_reviewer_backend,
};
use crate::store::{CrossReviewRecord, now_unix_secs};
use crate::trust::WorkspaceTrust;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeal_agents::{
    BackendEvent, BackendPermissionQuery, BackendPermissionReply, BackendTurnRequest,
    BridgeEndpointConfig, PermissionCallback,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, HookStage, ReviewSeverity, SandboxMode, ServerEvent,
};
use zeal_sandbox::SandboxPolicy;
use zeal_workspace::{compute_worktree_diff, find_git};

impl CoreEngine {
    /// Runs global and trusted project `[[pre_merge]]` hooks plus optional
    /// `require_pre_merge_review` gate before applying hunks into `workspace_root`.
    /// Returns `Some(reason)` if merging must be blocked.
    pub(super) async fn check_pre_merge_gates(
        &self,
        session_id: &str,
        workspace_root: &str,
        worktree_id: &str,
    ) -> Result<Option<String>, CoreError> {
        if self.config.review.require_pre_merge_review {
            let store = Arc::clone(&self.store);
            let wt_id = worktree_id.to_string();
            let reviews = blocking(move || store.list_cross_reviews_for_worktree(&wt_id)).await?;
            let Some(latest) = reviews.first() else {
                return Ok(Some(
                    "merge blocked: require_pre_merge_review is enabled and no cross-agent review exists for this worktree"
                        .to_string(),
                ));
            };
            if latest
                .findings
                .iter()
                .any(|f| f.severity == ReviewSeverity::Critical)
            {
                return Ok(Some(format!(
                    "merge blocked: cross-agent review '{}' contains Critical findings",
                    latest.id
                )));
            }
        }

        let store = Arc::clone(&self.store);
        let root_str = workspace_root.to_string();
        let hooks_dir = self.hooks_dir.clone();
        let hooks = blocking(move || {
            let trust = WorkspaceTrust::evaluate(&store, &root_str);
            let mut set = match hooks_dir {
                Some(dir) => match HookSet::load_global(&dir) {
                    Ok(h) => h,
                    Err(err) => return Err(CoreError::InvalidData(err)),
                },
                None => HookSet::default(),
            };
            set.extend(trust.policy.hooks.clone());
            Ok(set)
        })
        .await?;

        let root_path = Path::new(workspace_root);
        let cancel = CancellationToken::new();
        let shared = self.shared();
        for hook in hooks.stage(HookStage::PreMerge) {
            let outcome = run_hook(
                hook,
                HookContext {
                    session_id,
                    workspace_root: root_path,
                    tool: None,
                },
                None,
                &cancel,
            )
            .await;
            shared
                .emit(
                    session_id,
                    ServerEvent::HookCompleted {
                        stage: HookStage::PreMerge,
                        hook: hook.name.clone(),
                        ok: outcome.ok,
                        detail: outcome.detail.clone(),
                    },
                )
                .await;
            if !outcome.ok {
                return Ok(Some(format!(
                    "pre_merge hook '{}' failed: {}",
                    hook.name, outcome.detail
                )));
            }
        }

        Ok(None)
    }

    pub(super) async fn handle_request_cross_review(
        &self,
        session_id: String,
        worktree_id: String,
        reviewer_backend: Option<BackendKind>,
        reviewer_model: Option<String>,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let git_bin = self.config.checkpoints.git_binary.clone();
        let sid = session_id.clone();
        let wt_id = worktree_id.clone();
        let loaded = blocking(move || {
            let session = store.get_session(&sid)?;
            let wt = store.get_worktree(&wt_id)?;
            let wt_path = Path::new(&wt.path);
            let git = find_git(git_bin.as_deref(), wt_path)
                .map_err(|err| CoreError::Internal(err.to_string()))?;
            let diffs = compute_worktree_diff(&git, wt_path, &wt.base_oid)
                .map_err(|err| CoreError::Internal(err.to_string()))?;
            Ok((session, wt, diffs))
        })
        .await;
        let (session, wt, diffs) = match loaded {
            Ok(v) => v,
            Err(err) => {
                return Ok(CommandOutcome::Rejected {
                    reason: err.to_string(),
                });
            }
        };

        let available = self.backends.kinds();
        let configured = reviewer_backend.or(self.config.review.default_reviewer);
        let Some(chosen_kind) =
            select_reviewer_backend(session.active_backend, configured, &available)
        else {
            return Ok(CommandOutcome::Rejected {
                reason: "no reviewer backend is registered".to_string(),
            });
        };
        let Some(backend) = self.backends.get(chosen_kind) else {
            return Ok(CommandOutcome::Rejected {
                reason: format!(
                    "reviewer backend '{}' is not registered",
                    chosen_kind.as_str()
                ),
            });
        };

        if matches!(
            chosen_kind,
            BackendKind::Claude | BackendKind::Codex | BackendKind::Acp
        ) {
            let _ = self.ensure_bridge().await;
        }

        let diff_text = render_unified_diff_for_review(&diffs, MAX_REVIEW_DIFF_BYTES);
        let prompt = build_review_prompt(&diff_text);

        // Issue a strict read-only (Plan mode) capability token for the reviewer (D18).
        let reviewer_agent_id = format!("rev-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let wt_path = PathBuf::from(&wt.path);
        let rev_cap = AgentCapability {
            agent_id: reviewer_agent_id.clone(),
            session_id: session_id.clone(),
            workspace_root: PathBuf::from(&session.workspace_root),
            worktree_path: Some(wt_path.clone()),
            autonomy_mode: AutonomyMode::Plan,
            depth: 1,
            max_depth: DEFAULT_MAX_DELEGATION_DEPTH,
            enabled_plugins: HashSet::new(),
        };
        let token = self.capabilities.issue(rev_cap);
        struct ReviewTokenGuard(Arc<crate::bridge::CapabilityRegistry>, String);
        impl Drop for ReviewTokenGuard {
            fn drop(&mut self) {
                self.0.revoke(&self.1);
            }
        }
        let _guard = ReviewTokenGuard(Arc::clone(&self.capabilities), reviewer_agent_id.clone());

        let bridge_endpoint = self
            .bridge_url
            .get()
            .cloned()
            .map(|url| BridgeEndpointConfig {
                url,
                bearer_token: token.as_str().to_string(),
            });

        let sandbox_mode = if zeal_sandbox::SandboxRunner::capabilities().fs_write_isolation {
            SandboxMode::ReadOnly
        } else {
            SandboxMode::WorkspaceWrite
        };
        let sandbox_policy = SandboxPolicy {
            mode: sandbox_mode,
            workspace_root: wt_path.clone(),
            temp_dir: self.state_dir.join("sandbox-tmp").join(&reviewer_agent_id),
            extra_writable_roots: self.config.sandbox.extra_writable_roots.clone(),
            denied_read_paths: vec![self.state_dir.clone()],
            allow_network: self.config.sandbox.allow_network,
            max_memory_bytes: self
                .config
                .sandbox
                .max_memory_mb
                .map(|mb| mb.saturating_mul(1024 * 1024)),
            max_processes: self.config.sandbox.max_processes,
        };

        let turn_req = BackendTurnRequest {
            session_id: session_id.clone(),
            workspace_root: wt_path.clone(),
            prompt,
            external_session_id: None,
            model: reviewer_model,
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

        // Strict Plan-mode permission broker callback: denies all edits, shells, and asks.
        let broker = Arc::clone(&self.broker);
        let perm_sid = session_id.clone();
        let perm_aid = reviewer_agent_id.clone();
        let perm_backend = chosen_kind.as_str().to_string();
        let on_permission: PermissionCallback = Arc::new(move |query: BackendPermissionQuery| {
            let broker = Arc::clone(&broker);
            let perm_sid = perm_sid.clone();
            let perm_aid = perm_aid.clone();
            let perm_backend = perm_backend.clone();
            let wt_path = wt_path.clone();
            Box::pin(async move {
                let (action, target_paths, command) =
                    classify_review_tool(&query.tool_name, &query.input);
                if matches!(
                    action,
                    ToolActionKind::Edit | ToolActionKind::Shell | ToolActionKind::External
                ) {
                    return BackendPermissionReply::Deny {
                        message: "cross-agent reviewer runs in strict read-only Plan mode"
                            .to_string(),
                    };
                }
                let req = ToolPermissionRequest {
                    session_id: perm_sid,
                    agent_id: Some(perm_aid),
                    backend: perm_backend,
                    tool_name: query.tool_name,
                    action,
                    target_paths,
                    command,
                    raw_args_json: query.input.to_string(),
                };
                match broker.evaluate(AutonomyMode::Plan, &wt_path, &req) {
                    BrokerVerdict::Allow { .. } => BackendPermissionReply::Allow {
                        updated_input: Some(query.input),
                    },
                    BrokerVerdict::Deny { reason, .. } => {
                        BackendPermissionReply::Deny { message: reason }
                    }
                    BrokerVerdict::Ask { .. } => BackendPermissionReply::Deny {
                        message: "cross-agent reviewer runs in strict read-only Plan mode"
                            .to_string(),
                    },
                }
            })
        });

        let (ev_tx, mut ev_rx) = mpsc::channel::<BackendEvent>(128);
        let collect = tokio::spawn(async move {
            let mut out = String::new();
            while let Some(ev) = ev_rx.recv().await {
                if let BackendEvent::TokenDelta(delta) = ev {
                    out.push_str(&delta);
                }
            }
            out
        });

        let cancel = CancellationToken::new();
        let run_res = backend
            .run_turn(turn_req, ev_tx, on_permission, None, cancel)
            .await;
        let raw_output = collect.await.unwrap_or_default();
        if let Err(err) = run_res {
            return Ok(CommandOutcome::Rejected {
                reason: format!(
                    "cross-agent review failed: {}",
                    redact_secrets(&err.to_string())
                ),
            });
        }

        let findings = parse_review_findings(&raw_output);
        let record = CrossReviewRecord {
            id: format!("rev-{}", &Uuid::new_v4().simple().to_string()[..10]),
            session_id,
            worktree_id,
            author_agent_id: None,
            author_backend: session.active_backend,
            reviewer_backend: chosen_kind,
            diff_ref: wt.base_oid,
            findings,
            status: "completed".to_string(),
            created_at: now_unix_secs(),
        };
        let summary = record.to_summary();
        let store_ins = Arc::clone(&self.store);
        blocking(move || store_ins.insert_cross_review(&record)).await?;

        Ok(CommandOutcome::Direct(ServerEvent::CrossReviewCompleted {
            review: summary,
        }))
    }

    pub(super) async fn handle_address_review_findings(
        &self,
        session_id: String,
        review_id: String,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let rid = review_id.clone();
        let record = match blocking(move || store.get_cross_review(&rid)).await {
            Ok(rec) => rec,
            Err(err) => {
                return Ok(CommandOutcome::Rejected {
                    reason: err.to_string(),
                });
            }
        };
        let prompt = build_address_findings_prompt(&record.to_summary());
        Box::pin(self.handle_command(
            ClientCommand::SendMessage {
                session_id,
                content: prompt,
            },
            true,
        ))
        .await
    }
}

fn classify_review_tool(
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
