//! The local branches of the user's checkout, and switching between them without loss.

use crate::WorkspaceError;
use crate::compare::branch_choices;
use crate::git::GitBinary;
use crate::git_view::{try_rev_parse_commit, work_tree_of};
use crate::worktree::parse_porcelain;
use std::path::{Path, PathBuf};

/// One local branch, by its short name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBranch {
    pub name: String,
    /// The other worktree that has the branch checked out.
    pub checked_out_at: Option<PathBuf>,
}

/// What a checkout is on and what it can change to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutState {
    pub repo_root: PathBuf,
    /// `None` when `HEAD` is detached.
    pub current: Option<String>,
    /// Short commit of a detached `HEAD`.
    pub detached_at: Option<String>,
    /// No commit yet, so there is nothing to make a worktree from.
    pub unborn: bool,
    pub branches: Vec<LocalBranch>,
    /// Whether there are more branches than listed.
    pub partial: bool,
    /// Whether tracked files have uncommitted changes.
    pub dirty: bool,
}

/// Reads the local branches of the checkout that holds `root`. Uses no network.
pub fn checkout_state(git: &GitBinary, root: &Path) -> Result<CheckoutState, WorkspaceError> {
    let choices = branch_choices(git, root)?;
    let repo_root = work_tree_of(root)?;
    let git = git
        .with_work_tree(repo_root.clone())
        .with_line_endings(&repo_root)?;
    let short = |name: &str| name.strip_prefix("refs/heads/").unwrap_or(name).to_string();
    let current = choices.current.as_deref().map(short);
    let head = try_rev_parse_commit(&git, &repo_root, "HEAD")?;
    let listing = git.run_in_repo(&repo_root, ["worktree", "list", "--porcelain"])?;
    let worktrees = parse_porcelain(&String::from_utf8_lossy(&listing));
    let branches = choices
        .branches
        .iter()
        .map(|full| {
            let name = short(full);
            let checked_out_at = (current.as_deref() != Some(name.as_str()))
                .then(|| {
                    worktrees
                        .iter()
                        .find(|w| !w.prunable && w.branch == *full)
                        .map(|w| w.path.clone())
                })
                .flatten();
            LocalBranch {
                name,
                checked_out_at,
            }
        })
        .collect();
    let status = git.run_in_repo(
        &repo_root,
        [
            "status",
            "--porcelain",
            "--untracked-files=no",
            "--ignore-submodules=dirty",
        ],
    )?;
    Ok(CheckoutState {
        detached_at: match (&current, &head) {
            (None, Some(oid)) => Some(oid.chars().take(8).collect()),
            _ => None,
        },
        unborn: head.is_none(),
        current,
        repo_root,
        branches,
        partial: choices.partial,
        dirty: !status.is_empty(),
    })
}

/// Checks out the local branch `branch`, or explains why that could lose work.
pub fn switch_branch(git: &GitBinary, root: &Path, branch: &str) -> Result<(), WorkspaceError> {
    let refuse = |reason: String| Err(WorkspaceError::Unsupported(reason));
    let state = checkout_state(git, root)?;
    let git = git
        .with_work_tree(state.repo_root.clone())
        .with_line_endings(&state.repo_root)?;
    let full = format!("refs/heads/{branch}");
    let exists = !branch.starts_with('-')
        && git
            .run_in_repo_optional(&state.repo_root, ["show-ref", "--verify", "-q", &full])?
            .is_some();
    if !exists {
        return refuse(format!("there is no local branch '{branch}'"));
    }
    if state.current.as_deref() == Some(branch) {
        return Ok(());
    }
    if let Some(path) = state
        .branches
        .iter()
        .find(|b| b.name == branch)
        .and_then(|b| b.checked_out_at.as_ref())
    {
        return refuse(format!(
            "'{branch}' is checked out in the worktree {}",
            path.display()
        ));
    }
    if state.dirty {
        return refuse(
            "this checkout has uncommitted changes; commit them, or work in a new worktree"
                .to_string(),
        );
    }
    if state.detached_at.is_some() {
        let holders = git.run_in_repo(
            &state.repo_root,
            ["for-each-ref", "--count=1", "--contains", "HEAD"],
        )?;
        if holders.is_empty() {
            return refuse(
                "the detached HEAD has commits that are on no branch; create a branch for them first"
                    .to_string(),
            );
        }
    }
    refuse_filtered_files(&git, &state.repo_root, &full)?;
    git.run_in_repo(
        &state.repo_root,
        [
            "switch",
            "--quiet",
            "--no-guess",
            "--no-overwrite-ignore",
            "--no-recurse-submodules",
            branch,
        ],
    )?;
    Ok(())
}

/// Zeal runs no filters such as Git LFS, so a switch would write their stored form into the
/// user's files.
fn refuse_filtered_files(git: &GitBinary, root: &Path, target: &str) -> Result<(), WorkspaceError> {
    if try_rev_parse_commit(git, root, "HEAD")?.is_none() {
        return Ok(());
    }
    let changed = git.run_in_repo(
        root,
        ["diff", "--name-only", "-z", "--no-renames", "HEAD", target],
    )?;
    if changed.is_empty() {
        return Ok(());
    }
    let attributes =
        git.run_in_repo_with_stdin(root, ["check-attr", "-z", "--stdin", "filter"], changed)?;
    // Records of path, attribute and value.
    let mut fields = attributes.split(|byte| *byte == 0);
    while let (Some(path), Some(_), Some(value)) = (fields.next(), fields.next(), fields.next()) {
        if !matches!(value, b"unspecified" | b"unset") {
            return Err(WorkspaceError::Unsupported(format!(
                "'{}' uses a Git filter (such as LFS), which Zeal does not run; switch in a terminal",
                String::from_utf8_lossy(path)
            )));
        }
    }
    Ok(())
}
