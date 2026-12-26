//! Local storage of Zeal: its size on disk, and removal of worktrees nobody needs.

use crate::CoreError;
use crate::store::EventStore;
use crate::trust::is_link;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use tracing::warn;
use zeal_protocol::{DiskUsageReport, KeptWorktree, WorktreeStatus};
use zeal_workspace::{CleanRemoval, WorktreeManager, find_git};

/// Database files in the state directory: SQLite keeps new data in the second and third.
const DB_FILES: [&str; 3] = ["zeal.db", "zeal.db-wal", "zeal.db-shm"];

/// Worktrees that a task, subagent, or review works in right now.
///
/// The store learns about some of these uses only when they end, or after the worktree
/// was created, so it cannot tell alone that a worktree is free.
#[derive(Default)]
pub(crate) struct WorktreeUses(Mutex<HashMap<String, Slot>>);

enum Slot {
    Used(usize),
    Removing,
}

/// Keeps a worktree from being cleaned up while it lives.
pub(crate) struct WorktreeUse {
    uses: Arc<WorktreeUses>,
    id: String,
}

/// Keeps a worktree from being used while it is removed.
struct WorktreeRemoval<'a> {
    uses: &'a WorktreeUses,
    id: &'a str,
}

impl WorktreeUses {
    /// Marks worktree `id` as used, or returns `None` while it is being removed.
    pub fn acquire(self: &Arc<Self>, id: &str) -> Option<WorktreeUse> {
        let mut slots = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match slots.entry(id.to_string()).or_insert(Slot::Used(0)) {
            Slot::Used(count) => *count += 1,
            Slot::Removing => return None,
        }
        Some(WorktreeUse {
            uses: Arc::clone(self),
            id: id.to_string(),
        })
    }

    /// Claims worktree `id` for removal, or returns `None` while it is used.
    fn claim<'a>(&'a self, id: &'a str) -> Option<WorktreeRemoval<'a>> {
        let mut slots = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slots.contains_key(id) {
            return None;
        }
        slots.insert(id.to_string(), Slot::Removing);
        Some(WorktreeRemoval { uses: self, id })
    }
}

impl Drop for WorktreeUse {
    fn drop(&mut self) {
        let mut slots = self.uses.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(Slot::Used(count)) = slots.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                slots.remove(&self.id);
            }
        }
    }
}

impl Drop for WorktreeRemoval<'_> {
    fn drop(&mut self) {
        let mut slots = self.uses.0.lock().unwrap_or_else(PoisonError::into_inner);
        slots.remove(self.id);
    }
}

/// Measures the database, all shadow repositories, and the worktrees of `workspace_root`.
pub(crate) fn disk_usage(
    store: &EventStore,
    state_dir: &Path,
    workspace_root: &str,
) -> Result<DiskUsageReport, CoreError> {
    let worktrees = store.list_worktrees_for_workspace(workspace_root)?;
    let worktree_count = worktrees
        .iter()
        .filter(|worktree| Path::new(&worktree.path).is_dir())
        .count();
    Ok(DiskUsageReport {
        db_bytes: DB_FILES
            .iter()
            .map(|name| tree_bytes(&state_dir.join(name)))
            .sum(),
        shadow_bytes: tree_bytes(&state_dir.join("shadows")),
        worktree_count: u32::try_from(worktree_count).unwrap_or(u32::MAX),
    })
}

/// Size of the files at and below `path`. Links count nothing and are not followed.
/// What cannot be read counts nothing either, such as a file that was just deleted.
fn tree_bytes(path: &Path) -> u64 {
    let mut bytes = 0;
    let mut pending: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(path) = pending.pop() {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() {
            let entries = fs::read_dir(&path).into_iter().flatten().flatten();
            pending.extend(entries.map(|entry| entry.path()));
        } else {
            bytes += meta.len();
        }
    }
    bytes
}

/// Removes the worktrees of `workspace_root` that Zeal made, that nothing uses, and that
/// hold no work of their own. Returns how many it removed, and why it kept the others.
///
/// `session_works` tells whether a session has a turn queued or running.
pub(crate) fn clean_up_worktrees(
    store: &EventStore,
    uses: &WorktreeUses,
    git_binary: Option<&Path>,
    workspace_root: &str,
    session_works: impl Fn(&str) -> bool,
) -> Result<(u32, Vec<KeptWorktree>), CoreError> {
    let worktrees: Vec<_> = store
        .list_worktrees_for_workspace(workspace_root)?
        .into_iter()
        .filter(|worktree| worktree.status != WorktreeStatus::Discarded)
        .collect();
    if worktrees.is_empty() {
        return Ok((0, Vec::new()));
    }
    let root = PathBuf::from(workspace_root);
    let manager = find_git(git_binary, &root)
        .and_then(|git| WorktreeManager::new(git, root))
        .map_err(|err| CoreError::InvalidData(err.to_string()))?;

    let mut removed = 0;
    let mut kept = Vec::new();
    for worktree in worktrees {
        // The claim is held until the store has recorded the removal.
        let claim = uses.claim(&worktree.id);
        let reason = if claim.is_none() {
            Some("a task, subagent, or review is using it".to_string())
        } else if let Some(reason) =
            store.worktree_active_use_reason(&worktree.id, &worktree.path)?
        {
            Some(reason.to_string())
        } else if session_works(&worktree.session_id) {
            Some("its session is working".to_string())
        } else {
            match manager.remove_if_clean(&worktree.id, Path::new(&worktree.path), &worktree.branch)
            {
                Ok(CleanRemoval::Removed) => {
                    removed += 1;
                    None
                }
                Ok(CleanRemoval::Gone) => None,
                Ok(CleanRemoval::Kept(reason)) => Some(reason),
                Err(err) => {
                    warn!(worktree_id = %worktree.id, error = %err, "could not clean up a worktree");
                    Some(err.to_string())
                }
            }
        };
        match reason {
            Some(reason) => kept.push(KeptWorktree {
                worktree_id: worktree.id.clone(),
                path: worktree.path.clone(),
                reason,
            }),
            None => {
                store.update_worktree_status(&worktree.id, WorktreeStatus::Discarded)?;
            }
        }
        drop(claim);
    }
    Ok((removed, kept))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worktree_is_either_used_or_removed() {
        let uses = Arc::new(WorktreeUses::default());
        let first = uses.acquire("wt").expect("free");
        let second = uses.acquire("wt").expect("shared");
        assert!(uses.claim("wt").is_none());
        drop(first);
        assert!(uses.claim("wt").is_none(), "one use is left");
        drop(second);

        let claim = uses.claim("wt").expect("free again");
        assert!(uses.acquire("wt").is_none());
        assert!(uses.claim("wt").is_none(), "claimed once");
        assert!(uses.acquire("other").is_some());
        drop(claim);
        assert!(uses.acquire("wt").is_some());
    }
}
