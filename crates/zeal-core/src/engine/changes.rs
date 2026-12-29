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
    ChangeAttribution, ChangeFileKind, ChangeUnavailableReason, CheckoutMode, ServerEvent,
    SessionChangeEntry, SessionChangesStatus, SessionCheckoutIdentity, WorktreeStatus,
};
use zeal_workspace::{
    ReviewFile, ReviewFileKind, ReviewUnavailableReason, find_git, review_changes_summary,
    review_detail, workspace_git_info,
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
        let trust = WorkspaceTrust::evaluate(&store, &session_root);
        let latest_globs = store
            .latest_workspace_protected_globs(&session_root)
            .unwrap_or_default();
        let protected = workspace_globs(&broker, &trust, latest_globs);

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
