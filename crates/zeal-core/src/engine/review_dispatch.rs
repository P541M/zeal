//! Cross-agent review and `pre_merge` hook gate wiring on [`CoreEngine`].

use super::{CommandOutcome, CoreEngine, blocking};
use crate::CoreError;
use crate::activity;
use crate::bridge::{AgentCapability, DEFAULT_MAX_DELEGATION_DEPTH};
use crate::hooks::{HookContext, HookSet, run_hook};
use crate::permissions::{
    BrokerVerdict, PermissionBroker, ToolActionKind, ToolPermissionRequest, redact_secrets,
};
use crate::review::{
    MAX_REVIEW_DIFF_BYTES, build_address_findings_prompt, build_review_prompt,
    parse_review_findings, render_unified_diff_for_review, select_reviewer_backend,
};
use crate::store::{CrossReviewRecord, now_unix_secs};
use crate::trust::WorkspaceTrust;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;
use zeal_agents::{
    BackendEvent, BackendPermissionQuery, BackendPermissionReply, BackendTurnRequest,
    BridgeEndpointConfig, ChildPidCallback, PermissionCallback,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, HookStage, ReviewSeverity, SandboxMode, ServerEvent, WorktreeStatus,
};
use zeal_sandbox::SandboxPolicy;
use zeal_workspace::{compute_worktree_diff, find_git};

const CROSS_REVIEW_TIMEOUT: Duration = Duration::from_secs(300);

fn diff_sha256(diff_text: &str) -> String {
    let digest = Sha256::digest(diff_text.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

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
            let git_bin = self.config.checkpoints.git_binary.clone();
            let (reviews, current_diff_hash) = blocking(move || {
                let wt = store.get_worktree(&wt_id)?;
                let wt_path = Path::new(&wt.path);
                let git = find_git(git_bin.as_deref(), wt_path)
                    .map_err(|err| CoreError::Internal(err.to_string()))?;
                let diffs = compute_worktree_diff(&git, wt_path, &wt.base_oid)
                    .map_err(|err| CoreError::Internal(err.to_string()))?;
                let hash = diff_sha256(&render_unified_diff_for_review(
                    &diffs,
                    MAX_REVIEW_DIFF_BYTES,
                ));
                let reviews = store.list_cross_reviews_for_worktree(&wt_id)?;
                Ok((reviews, hash))
            })
            .await?;
            let Some(latest) = reviews.first() else {
                return Ok(Some(
                    "merge blocked: require_pre_merge_review is enabled and no cross-agent review exists for this worktree"
                        .to_string(),
                ));
            };
            if latest.diff_ref != current_diff_hash {
                return Ok(Some(format!(
                    "merge blocked: cross-agent review '{}' is stale (worktree changed after review)",
                    latest.id
                )));
            }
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

        let spawned_pids: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let on_spawn: ChildPidCallback = {
            let slot = Arc::clone(&self.child_pid_hook);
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

        let root_path = Path::new(workspace_root);
        let cancel = self.bridge_cancel.child_token();
        let shared = self.shared();
        for hook in hooks.stage(HookStage::PreMerge) {
            let outcome = run_hook(
                hook,
                HookContext {
                    session_id,
                    workspace_root: root_path,
                    tool: None,
                },
                Some(&on_spawn),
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
                self.unregister_pids(&spawned_pids);
                return Ok(Some(format!(
                    "pre_merge hook '{}' failed: {}",
                    hook.name, outcome.detail
                )));
            }
        }
        self.unregister_pids(&spawned_pids);

        Ok(None)
    }

    fn unregister_pids(&self, spawned_pids: &Arc<Mutex<Vec<u32>>>) {
        if let Some(exit_cb) = self.child_pid_exit_hook.lock().ok().and_then(|s| s.clone())
            && let Ok(mut pids) = spawned_pids.lock()
        {
            for pid in pids.drain(..) {
                exit_cb(pid);
            }
        }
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
            if wt.session_id != sid {
                return Err(CoreError::InvalidData(format!(
                    "worktree '{wt_id}' does not belong to session '{sid}'"
                )));
            }
            let trust = WorkspaceTrust::evaluate(&store, &session.workspace_root);
            let wt_path = Path::new(&wt.path);
            let git = find_git(git_bin.as_deref(), wt_path)
                .map_err(|err| CoreError::Internal(err.to_string()))?;
            let diffs = compute_worktree_diff(&git, wt_path, &wt.base_oid)
                .map_err(|err| CoreError::Internal(err.to_string()))?;
            Ok((session, wt, trust, diffs))
        })
        .await;
        let (session, wt, trust, diffs) = match loaded {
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
        let diff_hash = diff_sha256(&diff_text);
        let prompt = build_review_prompt(&diff_text);

        // Issue a strict read-only (Plan mode) capability token with depth == max_depth
        // so cross-reviewers cannot mutate files or spawn nested subagents (D18).
        let reviewer_agent_id = format!("rev-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let wt_path = PathBuf::from(&wt.path);
        let rev_cap = AgentCapability {
            agent_id: reviewer_agent_id.clone(),
            session_id: session_id.clone(),
            workspace_root: PathBuf::from(&session.workspace_root),
            worktree_path: Some(wt_path.clone()),
            autonomy_mode: AutonomyMode::Plan,
            depth: DEFAULT_MAX_DELEGATION_DEPTH,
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

        let protected_globs: Vec<String> = self
            .broker
            .protected_globs(&trust.policy.overlay)
            .cloned()
            .collect();

        let spawned_pids: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let on_spawn: ChildPidCallback = {
            let slot = Arc::clone(&self.child_pid_hook);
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
            workspace_root: wt_path.clone(),
            prompt,
            external_session_id: None,
            model: reviewer_model,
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

        // Strict Plan-mode permission broker callback using canonical classifier & overlay.
        let broker = Arc::clone(&self.broker);
        let overlay = trust.policy.overlay.clone();
        let perm_sid = session_id.clone();
        let perm_aid = reviewer_agent_id.clone();
        let perm_backend = chosen_kind.as_str().to_string();
        let on_permission: PermissionCallback = Arc::new(move |query: BackendPermissionQuery| {
            let broker = Arc::clone(&broker);
            let overlay = overlay.clone();
            let perm_sid = perm_sid.clone();
            let perm_aid = perm_aid.clone();
            let perm_backend = perm_backend.clone();
            let wt_path = wt_path.clone();
            Box::pin(async move {
                let (action, target_paths, command) = if chosen_kind == BackendKind::Native {
                    PermissionBroker::classify_native_tool(&query.tool_name, &query.input, &wt_path)
                } else {
                    PermissionBroker::classify_tool(&query.tool_name, &query.input, &wt_path)
                };
                if !matches!(action, ToolActionKind::Read | ToolActionKind::Search) {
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
                match broker.evaluate_with_overlay(AutonomyMode::Plan, &wt_path, &req, &overlay) {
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
        let activity_store = Arc::clone(&self.store);
        let activity_sid = session_id.clone();
        let collect = tokio::spawn(async move {
            let mut out = String::new();
            while let Some(ev) = ev_rx.recv().await {
                activity::record_event(&activity_store, &activity_sid, chosen_kind, &ev).await;
                if let BackendEvent::TokenDelta(delta) = ev {
                    out.push_str(&delta);
                }
            }
            out
        });

        let cancel = self.bridge_cancel.child_token();
        let run_res = tokio::time::timeout(
            CROSS_REVIEW_TIMEOUT,
            backend.run_turn(turn_req, ev_tx, on_permission, Some(on_spawn), cancel),
        )
        .await;
        self.unregister_pids(&spawned_pids);
        let raw_output = collect.await.unwrap_or_default();
        match run_res {
            Err(_) => {
                return Ok(CommandOutcome::Rejected {
                    reason: "cross-agent review timed out".to_string(),
                });
            }
            Ok(Err(err)) => {
                return Ok(CommandOutcome::Rejected {
                    reason: format!(
                        "cross-agent review failed: {}",
                        redact_secrets(&err.to_string())
                    ),
                });
            }
            Ok(Ok(())) => {}
        }

        let findings = parse_review_findings(&raw_output);
        let record = CrossReviewRecord {
            id: format!("rev-{}", &Uuid::new_v4().simple().to_string()[..10]),
            session_id,
            worktree_id,
            author_agent_id: None,
            author_backend: session.active_backend,
            reviewer_backend: chosen_kind,
            diff_ref: diff_hash,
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
        let sid = session_id.clone();
        let (record, work_dir_override) = match blocking(move || {
            let rec = store.get_cross_review(&rid)?;
            if rec.session_id != sid {
                return Err(CoreError::InvalidData(format!(
                    "cross-review '{rid}' does not belong to session '{sid}'"
                )));
            }
            let wt_override = store
                .get_worktree(&rec.worktree_id)
                .ok()
                .filter(|wt| wt.status == WorktreeStatus::Active && Path::new(&wt.path).is_dir())
                .map(|wt| PathBuf::from(wt.path));
            Ok((rec, wt_override))
        })
        .await
        {
            Ok(v) => v,
            Err(err) => {
                return Ok(CommandOutcome::Rejected {
                    reason: err.to_string(),
                });
            }
        };
        let prompt = build_address_findings_prompt(&record.to_summary());
        self.enqueue_user_turn(session_id, prompt, false, work_dir_override)
            .await
    }
}
