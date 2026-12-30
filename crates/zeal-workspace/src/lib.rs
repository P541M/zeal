//! Shadow Git checkpoints of a workspace, isolated from the user's own repository.

mod branches;
mod compare;
mod diff;
mod filter;
mod git;
mod git_view;
mod shadow;
mod worktree;

pub use branches::{CheckoutState, LocalBranch, checkout_state, switch_branch};
pub use compare::{
    BranchChoices, ComparedRevisions, branch_choices, compare_detail, compare_summary,
    resolve_comparison,
};
pub use diff::{
    ApplyReport, ReviewChanges, ReviewFile, ReviewFileKind, ReviewUnavailableReason,
    WorkspaceDiffHunk, WorkspaceDiffLine, WorkspaceDiffLineKind, WorkspaceFileDiff,
    WorkspaceFileDiffStatus, apply_selected_hunks, compute_worktree_diff, review_changes,
    review_changes_summary, review_detail,
};
pub use filter::{is_builtin_secret, matches_protected_glob};
#[doc(hidden)]
pub use git::redact_git_text;
pub use git::{GitBinary, MIN_GIT_VERSION, find_git};
pub use git_view::{GitView, diff_stat, git_view, github_origin, workspace_git_info};
pub use shadow::{
    RestoreReport, RestoreTarget, ShadowDiffSummary, ShadowOptions, ShadowRepo, SkipReason,
    SkippedFile, Snapshot,
};
pub use worktree::{
    CleanRemoval, WorktreeInfo, WorktreeManager, leads_through_link, resolve_worktree_execution_dir,
};

use std::path::PathBuf;
use thiserror::Error;

/// Errors returned by shadow repository operations.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// No usable `git` executable was found.
    #[error("git is not available: {0}")]
    GitUnavailable(String),

    /// A shadow git command failed or timed out.
    #[error("shadow git `{command}` failed: {detail}")]
    Git { command: String, detail: String },

    /// The workspace must not be checkpointed (for example a drive root).
    #[error("workspace cannot be checkpointed: {0}")]
    Unsupported(String),

    /// Too many or too large changes for one checkpoint.
    #[error("checkpoint is too large: {0}")]
    TooLarge(String),

    /// Files are held open by another process. Nothing was changed.
    #[error("files are in use by another program: {}", .0.join(", "))]
    Locked(Vec<String>),

    /// Files changed between the safety checkpoint and the restore. Nothing was changed.
    #[error("files changed while rewinding, try again: {}", .0.join(", "))]
    ChangedDuringRestore(Vec<String>),

    /// Restoring failed part-way. `rolled_back` tells whether the files were put back.
    #[error("restore failed at '{path}': {detail} ({})", if *.rolled_back {
        "all files were put back".to_string()
    } else {
        format!("some files could not be put back; the content is in safety checkpoint {safety_commit}")
    })]
    RestoreFailed {
        path: String,
        detail: String,
        rolled_back: bool,
        safety_commit: String,
    },

    /// Selective hunk application conflicted with the target checkout. Nothing was changed.
    #[error("diff conflict: {0}")]
    Conflict(String),

    /// Filesystem error.
    #[error("I/O error at '{}': {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl WorkspaceError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
