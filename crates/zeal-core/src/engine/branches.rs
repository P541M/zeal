//! The branch picker: the local branches of a chat's checkout, and switching between them.

use super::{CommandOutcome, CoreEngine, blocking};
use crate::CoreError;
use crate::permissions::{canonicalize_with_ancestors, path_starts_with};
use crate::trust::workspace_key;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeal_protocol::{
    CheckoutBranch, CheckoutBranchList, ServerEvent, WorktreeStatus, redact_secrets,
};
use zeal_workspace::{CheckoutState, WorkspaceError, checkout_state, find_git, switch_branch};

const IN_WORKTREE: &str = "This chat works in its own worktree. Start a new chat to use another \
                           branch.";
const BUSY: &str = "Work is running in this project. Wait for it to finish or cancel it, then \
                    switch.";

fn reason(err: WorkspaceError) -> String {
    redact_secrets(&match err {
        WorkspaceError::Unsupported(msg) => msg,
        other => other.to_string(),
    })
}

/// The chat's folder, and whether the chat is bound to a worktree.
async fn session_checkout(
    engine: &CoreEngine,
    session_id: &str,
) -> Result<(PathBuf, bool), CoreError> {
    let store = Arc::clone(&engine.store);
    let sid = session_id.to_string();
    blocking(move || {
        let session = store.get_session(&sid)?;
        let bound = store
            .list_worktrees(&sid)?
            .iter()
            .any(|w| w.status == WorktreeStatus::Active);
        Ok((PathBuf::from(session.workspace_root), bound))
    })
    .await
}

const NOT_GIT: &str = "This folder is not in a Git repository, so there are no branches to \
                       choose.";

async fn read_state(engine: &CoreEngine, root: &Path) -> Result<CheckoutState, CoreError> {
    let configured = engine.config().checkpoints.git_binary.clone();
    let root = root.to_path_buf();
    if !root.ancestors().any(|dir| dir.join(".git").exists()) {
        return Err(CoreError::Internal(NOT_GIT.to_string()));
    }
    blocking(move || {
        Ok(find_git(configured.as_deref(), &root)
            .and_then(|git| checkout_state(&git, &root))
            .map_err(reason))
    })
    .await?
    .map_err(CoreError::Internal)
}

/// Chats whose folder is in the repository at `repo_root` or above it. One with a worktree
/// counts too: a turn that started before the worktree was made still works here.
async fn sessions_in_checkout(
    engine: &CoreEngine,
    repo_root: &Path,
) -> Result<Vec<(String, String)>, CoreError> {
    let store = Arc::clone(&engine.store);
    let repo = canonicalize_with_ancestors(repo_root);
    blocking(move || {
        let mut found = Vec::new();
        for session in store.list_sessions()? {
            let root = canonicalize_with_ancestors(Path::new(&session.workspace_root));
            if !path_starts_with(&root, &repo) && !path_starts_with(&repo, &root) {
                continue;
            }
            found.push((session.id, session.workspace_root));
        }
        Ok(found)
    })
    .await
}

async fn background_work(engine: &CoreEngine) -> bool {
    engine.queue.running_count().await + engine.orchestrator.running_count() > 0
}

pub(super) async fn handle_list(
    engine: &CoreEngine,
    session_id: String,
) -> Result<CommandOutcome, CoreError> {
    let (root, bound) = session_checkout(engine, &session_id).await?;
    let folder = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    };
    let list = match read_state(engine, &root).await {
        Err(err) => CheckoutBranchList {
            project: folder(&root),
            unavailable: Some(match err {
                CoreError::Internal(message) => message,
                other => other.to_string(),
            }),
            ..CheckoutBranchList::default()
        },
        Ok(state) => {
            let mut busy = background_work(engine).await;
            for (id, _) in sessions_in_checkout(engine, &state.repo_root).await? {
                busy |= engine.is_session_busy(&id).await;
            }
            let switch_blocked = if bound {
                Some(IN_WORKTREE.to_string())
            } else if busy {
                Some(BUSY.to_string())
            } else if state.dirty {
                Some(
                    "Uncommitted changes keep this checkout on its branch. Commit them, or work \
                     in a new worktree, which starts without them."
                        .to_string(),
                )
            } else {
                None
            };
            let worktree_blocked = if bound {
                Some(IN_WORKTREE.to_string())
            } else if state.unborn {
                Some("A worktree needs a first commit.".to_string())
            } else {
                None
            };
            CheckoutBranchList {
                project: folder(&state.repo_root),
                current: state.current,
                detached_at: state.detached_at,
                branches: state
                    .branches
                    .into_iter()
                    .map(|b| CheckoutBranch {
                        name: b.name,
                        worktree_path: b.checked_out_at.map(|p| p.to_string_lossy().into_owned()),
                    })
                    .collect(),
                partial: state.partial,
                dirty: state.dirty,
                unavailable: None,
                switch_blocked,
                worktree_blocked,
            }
        }
    };
    Ok(CommandOutcome::Direct(ServerEvent::CheckoutBranches {
        session_id,
        list,
    }))
}

pub(super) async fn handle_switch(
    engine: &CoreEngine,
    session_id: String,
    branch: String,
) -> Result<CommandOutcome, CoreError> {
    let rejected = |reason: String| Ok(CommandOutcome::Rejected { reason });
    let (root, bound) = session_checkout(engine, &session_id).await?;
    if bound {
        return rejected(IN_WORKTREE.to_string());
    }
    let state = match read_state(engine, &root).await {
        Ok(state) => state,
        Err(CoreError::Internal(message)) => return rejected(message),
        Err(err) => return Err(err),
    };
    // Held until Git is done, like the turns below.
    let Some(tasks) = engine.queue.hold_if_idle().await else {
        return rejected(BUSY.to_string());
    };
    if engine.orchestrator.running_count() > 0 {
        return rejected(BUSY.to_string());
    }
    let sessions = sessions_in_checkout(engine, &state.repo_root).await?;
    // Held until Git is done, so no turn can start in the middle of the switch.
    let turns = engine.session_turns.lock().await;
    let mut roots = BTreeMap::from([(
        workspace_key(&root).unwrap_or_else(|_| root.to_string_lossy().into_owned()),
        root.to_string_lossy().into_owned(),
    )]);
    for (id, session_root) in sessions {
        if turns
            .get(&id)
            .is_some_and(|turn| Arc::strong_count(&turn.busy) > 1)
        {
            return rejected(BUSY.to_string());
        }
        let key = workspace_key(Path::new(&session_root)).unwrap_or_else(|_| session_root.clone());
        roots.insert(key, session_root);
    }
    // The same claim as a rewind: compaction, side answers and restores wait too.
    let mut claims = Vec::new();
    if let Some(service) = &engine.checkpoints {
        for workspace in roots.values() {
            match service.try_begin_rewind(workspace) {
                Some(claim) => claims.push(claim),
                None => return rejected(BUSY.to_string()),
            }
        }
    }
    // As before a rewind: the new files can hold settings that a running server would act on,
    // and a server can keep files open.
    let mut pauses = Vec::new();
    for workspace in roots.values().map(Path::new) {
        let mcp = match &engine.extensions {
            Some(extensions) => Some(extensions.pause(workspace).await),
            None => None,
        };
        if mcp.as_ref().is_some_and(|pause| !pause.all_stopped()) {
            return rejected("An MCP server of this project did not stop. Try again.".to_string());
        }
        let lsp = match &engine.lsp {
            Some(lsp) => Some(lsp.pause(workspace).await),
            None => None,
        };
        pauses.push((mcp, lsp));
    }
    let configured = engine.config().checkpoints.git_binary.clone();
    let target = branch.clone();
    let switched = blocking(move || {
        Ok(find_git(configured.as_deref(), &root)
            .and_then(|git| switch_branch(&git, &root, &target))
            .map_err(reason))
    })
    .await?;
    drop((pauses, turns, claims, tasks));
    match switched {
        Ok(()) => {
            // Review would go on to show why an earlier worktree could not be made.
            engine.checkout_states.lock().await.remove(&session_id);
            Ok(CommandOutcome::Direct(ServerEvent::CheckoutSwitched {
                session_id,
                branch,
            }))
        }
        Err(reason) => rejected(reason),
    }
}
