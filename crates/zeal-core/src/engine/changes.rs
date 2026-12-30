//! Checkout resolution, baseline attribution, and read-only Git change queries.

use super::{
    CoreEngine, EngineShared, TurnScope, blocking, to_protocol_file_diff, workspace_globs,
};
use crate::CoreError;
use crate::store::{NewCheckoutBaseline, now_unix_secs};
use crate::trust::{WorkspaceTrust, workspace_key};
use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use zeal_protocol::{
    BranchComparison, BranchFileRequest, ChangeAttribution, ChangeFileKind,
    ChangeUnavailableReason, CheckoutMode, RevisionPair, ServerEvent, SessionChangeEntry,
    SessionChangesStatus, SessionCheckoutIdentity, TurnChangedFile, TurnChangesScope,
    TurnChangesSummary, WorktreeStatus,
};
use zeal_workspace::{
    ComparedRevisions, ReviewFile, ReviewFileKind, ReviewUnavailableReason, Snapshot,
    WorkspaceError, branch_choices, compare_detail, compare_summary, find_git, resolve_comparison,
    review_changes_summary, review_detail, workspace_git_info,
};

use super::CommandOutcome;

/// Tracks transient worktree creation state for a session so review queries
/// never fall back to the local checkout while creation is pending or failed.
#[derive(Debug, Clone)]
pub(super) enum WorktreeCreationState {
    Pending,
    Failed(String),
}

/// Optional test hook invoked when `CreateWorktree` begins.
pub type CreateWorktreeHook =
    Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

fn pending_identity() -> SessionCheckoutIdentity {
    SessionCheckoutIdentity {
        mode: CheckoutMode::Worktree,
        worktree_id: None,
        path: None,
        branch: None,
        base_oid: None,
        unborn: false,
        baseline_known: false,
    }
}

fn map_kind(kind: ReviewFileKind) -> ChangeFileKind {
    match kind {
        ReviewFileKind::Added => ChangeFileKind::Added,
        ReviewFileKind::Modified => ChangeFileKind::Modified,
        ReviewFileKind::Deleted => ChangeFileKind::Deleted,
        ReviewFileKind::Renamed => ChangeFileKind::Renamed,
        ReviewFileKind::Conflicted => ChangeFileKind::Conflicted,
    }
}

fn map_unavailable(reason: ReviewUnavailableReason) -> ChangeUnavailableReason {
    match reason {
        ReviewUnavailableReason::Binary => ChangeUnavailableReason::Binary,
        ReviewUnavailableReason::Oversized => ChangeUnavailableReason::Oversized,
        ReviewUnavailableReason::UnsupportedText => ChangeUnavailableReason::UnsupportedText,
        ReviewUnavailableReason::Conflicted => ChangeUnavailableReason::Conflicted,
        ReviewUnavailableReason::MissingOrUnreadable => {
            ChangeUnavailableReason::MissingOrUnreadable
        }
    }
}

fn compute_attribution(
    baseline_known: bool,
    dirty_paths: &HashSet<&str>,
    file: &ReviewFile,
) -> ChangeAttribution {
    if !baseline_known {
        return ChangeAttribution::OriginUnknown;
    }
    if dirty_paths.contains(file.path.as_str())
        || file
            .old_path
            .as_deref()
            .is_some_and(|old| dirty_paths.contains(old))
    {
        ChangeAttribution::AlreadyChanged
    } else {
        ChangeAttribution::ChangedDuringSession
    }
}

fn resolved_protected_globs(
    store: &crate::store::EventStore,
    broker: &crate::permissions::PermissionBroker,
    session_root: &str,
) -> Vec<String> {
    let trust = WorkspaceTrust::evaluate(store, session_root);
    let latest_globs = store
        .latest_workspace_protected_globs(session_root)
        .unwrap_or_default();
    workspace_globs(broker, &trust, latest_globs)
}

fn branch_error_reason(err: WorkspaceError) -> String {
    match err {
        WorkspaceError::Unsupported(msg) => msg,
        other => other.to_string(),
    }
}

pub(super) async fn handle_get_session_changes(
    engine: &CoreEngine,
    session_id: String,
    generation: u64,
    path: Option<String>,
) -> Result<CommandOutcome, CoreError> {
    let store = Arc::clone(&engine.store);
    let sid_lookup = session_id.clone();
    let session = blocking(move || store.get_session(&sid_lookup)).await?;

    // 1. Honor transient Pending / Failed worktree creation before inspecting disk.
    let creation_state = engine
        .checkout_states
        .lock()
        .await
        .get(&session.id)
        .cloned();
    match creation_state {
        Some(WorktreeCreationState::Pending) => {
            return Ok(CommandOutcome::Direct(ServerEvent::SessionChanges {
                session_id,
                generation,
                checkout: pending_identity(),
                status: SessionChangesStatus::Pending {
                    message: Some("Creating isolated worktree…".to_string()),
                },
            }));
        }
        Some(WorktreeCreationState::Failed(reason)) => {
            return Ok(CommandOutcome::Direct(ServerEvent::SessionChanges {
                session_id,
                generation,
                checkout: pending_identity(),
                status: SessionChangesStatus::Unavailable { reason },
            }));
        }
        None => {}
    }

    // 2. Check for an active managed worktree record (reconciling with #89).
    let store_wt = Arc::clone(&engine.store);
    let sid_wt = session.id.clone();
    let active_wt = blocking(move || {
        Ok(store_wt
            .list_worktrees(&sid_wt)?
            .into_iter()
            .find(|w| w.status == WorktreeStatus::Active))
    })
    .await?;

    let (mode, worktree_id, worktree_branch, base_arg, target_root, checkout_key, _wt_use) =
        if let Some(rec) = active_wt {
            match engine.resolve_session_worktree(&session).await {
                Ok(Some((effective_dir, wt_use))) => (
                    CheckoutMode::Worktree,
                    Some(rec.id.clone()),
                    Some(rec.branch.clone()),
                    Some(rec.base_oid),
                    effective_dir,
                    format!("worktree:{}", rec.id),
                    Some(wt_use),
                ),
                Ok(None) => {
                    return Ok(CommandOutcome::Direct(ServerEvent::SessionChanges {
                        session_id,
                        generation,
                        checkout: SessionCheckoutIdentity {
                            mode: CheckoutMode::Worktree,
                            worktree_id: Some(rec.id),
                            path: None,
                            branch: Some(rec.branch),
                            base_oid: Some(rec.base_oid),
                            unborn: false,
                            baseline_known: false,
                        },
                        status: SessionChangesStatus::Unavailable {
                            reason: "Active worktree changed; refresh to retry.".to_string(),
                        },
                    }));
                }
                Err(reason) => {
                    return Ok(CommandOutcome::Direct(ServerEvent::SessionChanges {
                        session_id,
                        generation,
                        checkout: SessionCheckoutIdentity {
                            mode: CheckoutMode::Worktree,
                            worktree_id: Some(rec.id),
                            path: None,
                            branch: Some(rec.branch),
                            base_oid: Some(rec.base_oid),
                            unborn: false,
                            baseline_known: false,
                        },
                        status: SessionChangesStatus::Unavailable { reason },
                    }));
                }
            }
        } else {
            let root = PathBuf::from(&session.workspace_root);
            let key_suffix =
                workspace_key(&root).unwrap_or_else(|_| session.workspace_root.clone());
            let key = format!("local:{key_suffix}");
            (CheckoutMode::Local, None, None, None, root, key, None)
        };

    // 3. Perform Git inspection and attribution strictly on the blocking pool.
    let store = Arc::clone(&engine.store);
    let broker = Arc::clone(&engine.broker);
    let git_bin = engine.config().checkpoints.git_binary.clone();
    let session_root = session.workspace_root.clone();
    let sid = session_id.clone();

    let event = blocking(move || {
        let base_identity = SessionCheckoutIdentity {
            mode,
            worktree_id: worktree_id.clone(),
            path: Some(target_root.to_string_lossy().into_owned()),
            branch: worktree_branch.clone(),
            base_oid: base_arg.clone(),
            unborn: false,
            baseline_known: false,
        };

        if !target_root.is_dir() {
            return Ok(ServerEvent::SessionChanges {
                session_id: sid,
                generation,
                checkout: base_identity,
                status: SessionChangesStatus::Unavailable {
                    reason: "Checkout directory does not exist or is inaccessible.".to_string(),
                },
            });
        }

        let git = match find_git(git_bin.as_deref(), &target_root) {
            Ok(g) => g,
            Err(err) => {
                return Ok(ServerEvent::SessionChanges {
                    session_id: sid,
                    generation,
                    checkout: base_identity,
                    status: SessionChangesStatus::Unavailable {
                        reason: err.to_string(),
                    },
                });
            }
        };

        let (is_git_repo, git_branch) = workspace_git_info(&git, &target_root);
        if !is_git_repo {
            return Ok(ServerEvent::SessionChanges {
                session_id: sid,
                generation,
                checkout: base_identity,
                status: SessionChangesStatus::Unavailable {
                    reason: "This folder is not a Git repository.".to_string(),
                },
            });
        }

        let current_branch = git_branch.or(worktree_branch);
        let protected = resolved_protected_globs(&store, &broker, &session_root);

        let summary =
            match review_changes_summary(&git, &target_root, base_arg.as_deref(), &protected) {
                Ok(s) => s,
                Err(err) => {
                    return Ok(ServerEvent::SessionChanges {
                        session_id: sid,
                        generation,
                        checkout: SessionCheckoutIdentity {
                            branch: current_branch,
                            ..base_identity
                        },
                        status: SessionChangesStatus::Unavailable {
                            reason: err.to_string(),
                        },
                    });
                }
            };

        let baseline = store.get_checkout_baseline(&sid, &checkout_key)?;
        let baseline_known = baseline.as_ref().is_some_and(|b| {
            b.branch == current_branch
                && b.base_oid == summary.base_oid
                && b.unborn == summary.unborn
        });
        let dirty_set: HashSet<&str> = if baseline_known {
            baseline
                .as_ref()
                .map(|b| b.dirty_paths.iter().map(String::as_str).collect())
                .unwrap_or_default()
        } else {
            HashSet::new()
        };

        let checkout = SessionCheckoutIdentity {
            mode,
            worktree_id,
            path: Some(target_root.to_string_lossy().into_owned()),
            branch: current_branch,
            base_oid: summary.base_oid.clone(),
            unborn: summary.unborn,
            baseline_known,
        };

        let status = match path {
            None => {
                let files = summary
                    .files
                    .iter()
                    .map(|f| SessionChangeEntry {
                        path: f.path.clone(),
                        old_path: f.old_path.clone(),
                        kind: map_kind(f.kind),
                        untracked: f.untracked,
                        index_only: f.index_only,
                        added_lines: f.added_lines,
                        removed_lines: f.removed_lines,
                        unavailable: f.unavailable.map(map_unavailable),
                        attribution: compute_attribution(baseline_known, &dirty_set, f),
                    })
                    .collect();
                SessionChangesStatus::Summary {
                    files,
                    partial: summary.partial,
                }
            }
            Some(req_path) => {
                let Some(entry) = summary.files.iter().find(|f| f.path == req_path) else {
                    return Ok(ServerEvent::SessionChanges {
                        session_id: sid,
                        generation,
                        checkout,
                        status: SessionChangesStatus::Unavailable {
                            reason: format!(
                                "File '{req_path}' is no longer in the eligible checkout changes."
                            ),
                        },
                    });
                };
                if let Some(reason) = entry.unavailable {
                    return Ok(ServerEvent::SessionChanges {
                        session_id: sid,
                        generation,
                        checkout,
                        status: SessionChangesStatus::Unavailable {
                            reason: format!("Diff unavailable for '{req_path}': {reason:?}"),
                        },
                    });
                }
                let attribution = compute_attribution(baseline_known, &dirty_set, entry);
                match review_detail(
                    &git,
                    &target_root,
                    base_arg.as_deref(),
                    &protected,
                    &req_path,
                ) {
                    Ok(detail) => SessionChangesStatus::Detail {
                        file: to_protocol_file_diff(detail),
                        old_path: entry.old_path.clone(),
                        index_only: entry.index_only,
                        attribution,
                    },
                    Err(err) => SessionChangesStatus::Unavailable {
                        reason: err.to_string(),
                    },
                }
            }
        };

        Ok(ServerEvent::SessionChanges {
            session_id: sid,
            generation,
            checkout,
            status,
        })
    })
    .await?;

    Ok(CommandOutcome::Direct(event))
}

pub(super) async fn handle_get_branch_changes(
    engine: &CoreEngine,
    session_id: String,
    generation: u64,
    branch: Option<String>,
    base: Option<String>,
    file: Option<BranchFileRequest>,
) -> Result<CommandOutcome, CoreError> {
    let store = Arc::clone(&engine.store);
    let sid_lookup = session_id.clone();
    let session = blocking(move || store.get_session(&sid_lookup)).await?;

    let creation_state = engine
        .checkout_states
        .lock()
        .await
        .get(&session.id)
        .cloned();
    match creation_state {
        Some(WorktreeCreationState::Pending) => {
            return Ok(CommandOutcome::Direct(ServerEvent::BranchChanges {
                session_id,
                generation,
                comparison: BranchComparison::default(),
                status: SessionChangesStatus::Pending {
                    message: Some("Creating isolated worktree…".to_string()),
                },
            }));
        }
        Some(WorktreeCreationState::Failed(reason)) => {
            return Ok(CommandOutcome::Direct(ServerEvent::BranchChanges {
                session_id,
                generation,
                comparison: BranchComparison::default(),
                status: SessionChangesStatus::Unavailable { reason },
            }));
        }
        None => {}
    }

    let (target_root, wt_guard) = match engine.resolve_session_worktree(&session).await {
        Ok(Some((dir, guard))) => (dir, Some(guard)),
        Ok(None) => (PathBuf::from(&session.workspace_root), None),
        Err(reason) => {
            return Ok(CommandOutcome::Direct(ServerEvent::BranchChanges {
                session_id,
                generation,
                comparison: BranchComparison::default(),
                status: SessionChangesStatus::Unavailable { reason },
            }));
        }
    };

    let store = Arc::clone(&engine.store);
    let broker = Arc::clone(&engine.broker);
    let git_bin = engine.config().checkpoints.git_binary.clone();
    let session_root = session.workspace_root.clone();
    let sid = session_id.clone();

    let event = blocking(move || {
        let _wt_guard = wt_guard;

        if !target_root.is_dir() {
            return Ok(ServerEvent::BranchChanges {
                session_id: sid,
                generation,
                comparison: BranchComparison::default(),
                status: SessionChangesStatus::Unavailable {
                    reason: "Checkout directory does not exist or is inaccessible.".to_string(),
                },
            });
        }

        let git = match find_git(git_bin.as_deref(), &target_root) {
            Ok(g) => g,
            Err(err) => {
                return Ok(ServerEvent::BranchChanges {
                    session_id: sid,
                    generation,
                    comparison: BranchComparison::default(),
                    status: SessionChangesStatus::Unavailable {
                        reason: err.to_string(),
                    },
                });
            }
        };

        let (is_git_repo, _) = workspace_git_info(&git, &target_root);
        if !is_git_repo {
            return Ok(ServerEvent::BranchChanges {
                session_id: sid,
                generation,
                comparison: BranchComparison::default(),
                status: SessionChangesStatus::Unavailable {
                    reason: "This folder is not a Git repository.".to_string(),
                },
            });
        }

        let protected = resolved_protected_globs(&store, &broker, &session_root);

        if let Some(req) = file {
            let revs = ComparedRevisions {
                merge_base: req.revisions.merge_base_oid.clone(),
                tip: req.revisions.tip_oid.clone(),
            };
            let comparison = BranchComparison {
                revisions: Some(req.revisions),
                ..BranchComparison::default()
            };
            let status = match compare_detail(&git, &target_root, &revs, &protected, &req.path) {
                Ok((detail, old_path)) => SessionChangesStatus::Detail {
                    file: to_protocol_file_diff(detail),
                    old_path,
                    index_only: false,
                    attribution: ChangeAttribution::OriginUnknown,
                },
                Err(err) => SessionChangesStatus::Unavailable {
                    reason: branch_error_reason(err),
                },
            };
            return Ok(ServerEvent::BranchChanges {
                session_id: sid,
                generation,
                comparison,
                status,
            });
        }

        let choices = match branch_choices(&git, &target_root) {
            Ok(c) => c,
            Err(err) => {
                return Ok(ServerEvent::BranchChanges {
                    session_id: sid,
                    generation,
                    comparison: BranchComparison::default(),
                    status: SessionChangesStatus::Unavailable {
                        reason: branch_error_reason(err),
                    },
                });
            }
        };

        let effective_base = base.clone().or_else(|| choices.default_base.clone());
        let mut comparison = BranchComparison {
            branch: branch.clone().or_else(|| choices.current.clone()),
            base: effective_base.clone(),
            revisions: None,
            default_base: choices.default_base,
            branches: choices.branches,
            branches_partial: choices.partial,
        };

        let Some(base_ref) = effective_base else {
            return Ok(ServerEvent::BranchChanges {
                session_id: sid,
                generation,
                comparison,
                status: SessionChangesStatus::Unavailable {
                    reason: "No default branch was found. Choose a base.".to_string(),
                },
            });
        };

        let revs = match resolve_comparison(&git, &target_root, branch.as_deref(), &base_ref) {
            Ok(r) => r,
            Err(err) => {
                return Ok(ServerEvent::BranchChanges {
                    session_id: sid,
                    generation,
                    comparison,
                    status: SessionChangesStatus::Unavailable {
                        reason: branch_error_reason(err),
                    },
                });
            }
        };

        comparison.revisions = Some(RevisionPair {
            merge_base_oid: revs.merge_base.clone(),
            tip_oid: revs.tip.clone(),
        });

        let status = match compare_summary(&git, &target_root, &revs, &protected) {
            Ok(summary) => {
                let files = summary
                    .files
                    .iter()
                    .map(|f| SessionChangeEntry {
                        path: f.path.clone(),
                        old_path: f.old_path.clone(),
                        kind: map_kind(f.kind),
                        untracked: false,
                        index_only: false,
                        added_lines: f.added_lines,
                        removed_lines: f.removed_lines,
                        unavailable: f.unavailable.map(map_unavailable),
                        attribution: ChangeAttribution::OriginUnknown,
                    })
                    .collect();
                SessionChangesStatus::Summary {
                    files,
                    partial: summary.partial,
                }
            }
            Err(err) => SessionChangesStatus::Unavailable {
                reason: branch_error_reason(err),
            },
        };

        Ok(ServerEvent::BranchChanges {
            session_id: sid,
            generation,
            comparison,
            status,
        })
    })
    .await?;

    Ok(CommandOutcome::Direct(event))
}

/// Records the pre-execution dirty path baseline for a confirmed checkout if
/// none has been stored yet. Never writes a baseline on partial or failed reads.
pub(super) async fn capture_checkout_baseline_if_absent(
    shared: &EngineShared,
    scope: &TurnScope,
    is_worktree: bool,
) {
    let store = Arc::clone(&shared.store);
    let git_bin = shared.config.checkpoints.git_binary.clone();
    let session_id = scope.session_id.clone();
    let session_root = scope.session_root.clone();
    let exec_root = scope.workspace_root.clone();
    let protected = scope.protected_globs.clone();

    let _ = blocking(move || {
        let (checkout_key, base_oid, recorded_branch) = if is_worktree {
            let Some(rec) = store
                .list_worktrees(&session_id)?
                .into_iter()
                .find(|w| w.status == WorktreeStatus::Active)
            else {
                return Ok(());
            };
            (
                format!("worktree:{}", rec.id),
                Some(rec.base_oid),
                Some(rec.branch),
            )
        } else {
            let key_suffix = workspace_key(&session_root)
                .unwrap_or_else(|_| session_root.to_string_lossy().into_owned());
            (format!("local:{key_suffix}"), None, None)
        };

        if store
            .get_checkout_baseline(&session_id, &checkout_key)?
            .is_some()
        {
            return Ok(());
        }

        if !exec_root.is_dir() {
            return Ok(());
        }
        let Ok(git) = find_git(git_bin.as_deref(), &exec_root) else {
            return Ok(());
        };
        let (is_git_repo, git_branch) = workspace_git_info(&git, &exec_root);
        if !is_git_repo {
            return Ok(());
        }
        let Ok(summary) = review_changes_summary(&git, &exec_root, base_oid.as_deref(), &protected)
        else {
            return Ok(());
        };
        // Missing/truncated observations must never be persisted as a clean baseline.
        if summary.partial {
            return Ok(());
        }

        let mut dirty = BTreeSet::new();
        for f in &summary.files {
            dirty.insert(f.path.clone());
            if let Some(ref old) = f.old_path {
                dirty.insert(old.clone());
            }
        }
        let dirty_paths: Vec<String> = dirty.into_iter().collect();
        let branch = git_branch.or(recorded_branch);
        let checkout_path = Path::new(&exec_root).to_string_lossy().into_owned();

        let _ = store.record_checkout_baseline_if_absent(&NewCheckoutBaseline {
            session_id: &session_id,
            checkout_key: &checkout_key,
            checkout_path: &checkout_path,
            branch: branch.as_deref(),
            base_oid: summary.base_oid.as_deref(),
            unborn: summary.unborn,
            dirty_paths: &dirty_paths,
            captured_at: now_unix_secs(),
        });
        Ok(())
    })
    .await;
}

const MAX_TURN_SUMMARY_FILES: usize = 100;

fn to_turn_changed_file(file: ReviewFile) -> TurnChangedFile {
    TurnChangedFile {
        path: file.path,
        old_path: file.old_path,
        kind: map_kind(file.kind),
        added_lines: file.added_lines,
        removed_lines: file.removed_lines,
        unavailable: file.unavailable.map(map_unavailable),
    }
}

/// Computes the per-turn file change summary.
///
/// - When `turn_start_snapshot` is available, computes the exact shadow-repo delta
///   (`TurnChangesScope::TurnDelta`) without creating any commit or checkpoint ref.
/// - Otherwise, if mutating tools ran, falls back to `review_changes_summary` filtered
///   to `ChangedDuringSession` entries against the session checkout baseline
///   (`TurnChangesScope::SessionCheckout`), or returns `TurnChangesScope::Unavailable`.
pub(super) async fn compute_turn_changes_summary(
    shared: &EngineShared,
    scope: &TurnScope,
    turn_start_snapshot: Option<Snapshot>,
    mutating_tool_calls: u32,
    is_worktree: bool,
) -> TurnChangesSummary {
    if let (Some(service), Some(base_snapshot)) = (shared.checkpoints(), turn_start_snapshot) {
        let files = Arc::clone(service);
        let root = scope.workspace_root.to_string_lossy().into_owned();
        let protected = scope.protected_globs.clone();
        let res = tokio::task::spawn_blocking(move || {
            let repo = files.repo(&root)?;
            repo.diff_since_snapshot(&base_snapshot, &protected, MAX_TURN_SUMMARY_FILES)
        })
        .await;
        match res {
            Ok(Ok(diff)) => {
                return TurnChangesSummary {
                    scope: TurnChangesScope::TurnDelta,
                    files: diff.files.into_iter().map(to_turn_changed_file).collect(),
                    total_files: diff.total_files,
                    total_added: diff.total_added,
                    total_removed: diff.total_removed,
                    partial: diff.partial,
                };
            }
            Ok(Err(err)) => {
                return TurnChangesSummary::unavailable(crate::permissions::redact_secrets(
                    &format!("Could not compute turn diff: {err}"),
                ));
            }
            Err(_) => {
                return TurnChangesSummary::unavailable("Could not compute turn diff");
            }
        }
    }

    if mutating_tool_calls == 0 {
        return TurnChangesSummary::empty_turn_delta();
    }

    // Fallback when checkpoints are disabled or failed: inspect checkout baseline.
    let store = Arc::clone(&shared.store);
    let git_bin = shared.config.checkpoints.git_binary.clone();
    let session_id = scope.session_id.clone();
    let session_root = scope.session_root.clone();
    let exec_root = scope.workspace_root.clone();
    let protected = scope.protected_globs.clone();

    let fallback = blocking(move || {
        let (checkout_key, base_oid) = if is_worktree {
            let Some(rec) = store
                .list_worktrees(&session_id)?
                .into_iter()
                .find(|w| w.status == WorktreeStatus::Active)
            else {
                return Ok(TurnChangesSummary::unavailable(
                    "Checkpoints disabled and no active worktree baseline available",
                ));
            };
            (format!("worktree:{}", rec.id), Some(rec.base_oid))
        } else {
            let key_suffix = workspace_key(&session_root)
                .unwrap_or_else(|_| session_root.to_string_lossy().into_owned());
            (format!("local:{key_suffix}"), None)
        };

        let Some(baseline) = store.get_checkout_baseline(&session_id, &checkout_key)? else {
            return Ok(TurnChangesSummary::unavailable(
                "Checkpoints disabled; no session baseline available to isolate changes",
            ));
        };
        if !exec_root.is_dir() {
            return Ok(TurnChangesSummary::unavailable(
                "Workspace directory is unavailable",
            ));
        }
        let Ok(git) = find_git(git_bin.as_deref(), &exec_root) else {
            return Ok(TurnChangesSummary::unavailable(
                "Checkpoints disabled and Git is unavailable",
            ));
        };
        let (is_git_repo, _) = workspace_git_info(&git, &exec_root);
        if !is_git_repo {
            return Ok(TurnChangesSummary::unavailable(
                "Checkpoints disabled in a non-Git workspace",
            ));
        }
        let Ok(review) = review_changes_summary(&git, &exec_root, base_oid.as_deref(), &protected)
        else {
            return Ok(TurnChangesSummary::unavailable(
                "Could not read Git checkout changes",
            ));
        };

        let dirty_set: HashSet<&str> = baseline.dirty_paths.iter().map(String::as_str).collect();
        let mut session_files: Vec<TurnChangedFile> = review
            .files
            .into_iter()
            .filter(|f| {
                compute_attribution(true, &dirty_set, f) == ChangeAttribution::ChangedDuringSession
            })
            .map(to_turn_changed_file)
            .collect();
        let total_files = u32::try_from(session_files.len()).unwrap_or(u32::MAX);
        let mut total_added: u32 = 0;
        let mut total_removed: u32 = 0;
        for f in &session_files {
            total_added = total_added.saturating_add(f.added_lines.unwrap_or(0));
            total_removed = total_removed.saturating_add(f.removed_lines.unwrap_or(0));
        }
        let partial = review.partial || session_files.len() > MAX_TURN_SUMMARY_FILES;
        session_files.truncate(MAX_TURN_SUMMARY_FILES);

        Ok(TurnChangesSummary {
            scope: TurnChangesScope::SessionCheckout,
            files: session_files,
            total_files,
            total_added,
            total_removed,
            partial,
        })
    })
    .await;

    fallback.unwrap_or_else(|_| TurnChangesSummary::unavailable("Could not read checkout changes"))
}
