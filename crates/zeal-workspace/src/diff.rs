//! `similar`-based hunk diff engine with atomic, CRLF-preserving selective apply.

use crate::WorkspaceError;
use crate::filter::{is_builtin_secret, matches_protected_glob};
use crate::git::GitBinary;
use crate::git_view::{try_rev_parse_commit, work_tree_of};
use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

const CONTEXT_RADIUS: usize = 3;
const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
pub(crate) const MAX_REVIEW_FILE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_REVIEW_FILES: usize = 500;
pub(crate) const MAX_REVIEW_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Change classification for one entry in a read-only checkout review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewFileKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Conflicted,
}

/// Reason a review file cannot display line counts or inline diff hunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewUnavailableReason {
    Binary,
    Oversized,
    UnsupportedText,
    Conflicted,
    MissingOrUnreadable,
}

/// Summary row for one eligible changed file in a local or worktree checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFile {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: ReviewFileKind,
    pub untracked: bool,
    pub index_only: bool,
    pub added_lines: Option<u32>,
    pub removed_lines: Option<u32>,
    pub unavailable: Option<ReviewUnavailableReason>,
}

/// Full result of [`review_changes_summary`], including truncation and base metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewChanges {
    pub files: Vec<ReviewFile>,
    pub partial: bool,
    pub base_oid: Option<String>,
    pub unborn: bool,
}

/// Kind of line inside a [`WorkspaceDiffHunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceDiffLineKind {
    Context,
    Add,
    Remove,
}

/// One line inside a [`WorkspaceDiffHunk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDiffLine {
    pub kind: WorkspaceDiffLineKind,
    pub content: String,
}

/// One selectable unified diff hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDiffHunk {
    pub id: String,
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub lines: Vec<WorkspaceDiffLine>,
}

/// Change kind for a file in a worktree diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceFileDiffStatus {
    Added,
    Modified,
    Deleted,
}

/// Structured diff for one non-secret file in a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFileDiff {
    pub path: String,
    pub status: WorkspaceFileDiffStatus,
    pub hunks: Vec<WorkspaceDiffHunk>,
}

/// Summary of a successful [`apply_selected_hunks`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    pub applied_files: Vec<String>,
    pub applied_hunks: usize,
}

const EXCLUDED_CONTROL_DIRS: &[&str] = &[
    ".claude",
    ".codex",
    ".agent",
    ".agents",
    ".gemini",
    ".opencode",
];
const EXCLUDED_CONTROL_FILES: &[&str] = &[
    ".mcp.json",
    "opencode.json",
    "opencode.jsonc",
    "bunfig.toml",
];

pub(crate) fn is_excluded_diff_path(rel: &str) -> bool {
    if is_builtin_secret(rel) {
        return true;
    }
    let lower = rel.to_ascii_lowercase();
    let mut parts = lower.split('/').peekable();
    while let Some(part) = parts.next() {
        let name = part.trim_end_matches(['.', ' ']);
        if EXCLUDED_CONTROL_DIRS.contains(&name) {
            return true;
        }
        if parts.peek().is_none() && EXCLUDED_CONTROL_FILES.contains(&name) {
            return true;
        }
    }
    false
}

#[cfg(windows)]
pub(crate) fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Whether nothing is at a path. Unix reports `NotADirectory` when a parent is a file.
pub(crate) fn is_absent(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

pub(crate) fn check_no_symlink_inside(root: &Path, rel: &str) -> Result<(), WorkspaceError> {
    let real_root = std::fs::canonicalize(root).map_err(|err| WorkspaceError::io(root, err))?;
    let mut cur = root.to_path_buf();
    for comp in Path::new(rel).components() {
        cur.push(comp);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_link(&meta) {
                    return Err(WorkspaceError::Unsupported(format!(
                        "refusing symlink or junction in path '{rel}'"
                    )));
                }
                let real =
                    std::fs::canonicalize(&cur).map_err(|err| WorkspaceError::io(&cur, err))?;
                if !real.starts_with(&real_root) {
                    return Err(WorkspaceError::Unsupported(format!(
                        "path '{rel}' resolves outside root directory"
                    )));
                }
            }
            Err(err) if is_absent(&err) => break,
            Err(err) => return Err(WorkspaceError::io(&cur, err)),
        }
    }
    Ok(())
}

/// Computes structured hunk diffs for all modified, added, and deleted non-secret
/// UTF-8 files in `worktree_root` relative to `base_oid`.
pub fn compute_worktree_diff(
    git: &GitBinary,
    worktree_root: &Path,
    base_oid: &str,
) -> Result<Vec<WorkspaceFileDiff>, WorkspaceError> {
    let paths = collect_changed_paths(git, worktree_root, base_oid)?;
    let mut file_diffs = Vec::new();

    for rel in paths {
        if !is_safe_rel_path(&rel) || is_excluded_diff_path(&rel) {
            continue;
        }
        if check_no_symlink_inside(worktree_root, &rel).is_err() {
            continue;
        }
        let base_bytes = read_base_blob(git, worktree_root, base_oid, &rel)?;
        let wt_path = worktree_root.join(Path::new(&rel));
        let wt_bytes = match std::fs::read(&wt_path) {
            Ok(bytes) => Some(bytes),
            // There is no file any more if a directory took its place.
            Err(_) if wt_path.is_dir() => None,
            Err(err) if is_absent(&err) => None,
            Err(err) => return Err(WorkspaceError::io(&wt_path, err)),
        };

        let (status, base_str, wt_str) = match (base_bytes, wt_bytes) {
            (None, Some(wt)) => {
                let Ok(text) = String::from_utf8(wt) else {
                    continue;
                };
                (WorkspaceFileDiffStatus::Added, String::new(), text)
            }
            (Some(base), None) => {
                let Ok(text) = String::from_utf8(base) else {
                    continue;
                };
                (WorkspaceFileDiffStatus::Deleted, text, String::new())
            }
            (Some(base), Some(wt)) => {
                let (Ok(b), Ok(w)) = (String::from_utf8(base), String::from_utf8(wt)) else {
                    continue;
                };
                if b == w {
                    continue;
                }
                (WorkspaceFileDiffStatus::Modified, b, w)
            }
            (None, None) => continue,
        };

        let base_norm = base_str.replace("\r\n", "\n");
        let wt_norm = wt_str.replace("\r\n", "\n");
        let hunks = build_hunks(&rel, status, &base_norm, &wt_norm);
        if hunks.is_empty() {
            continue;
        }

        file_diffs.push(WorkspaceFileDiff {
            path: rel,
            status,
            hunks,
        });
    }

    Ok(file_diffs)
}

/// Computes a non-mutating summary of eligible changed files in `root`.
///
/// When `base` is `Some`, compares against that commit OID (managed worktree).
/// When `base` is `None`, compares against `HEAD`, or the empty tree when the
/// repository has an unborn branch.
pub fn review_changes(
    git: &GitBinary,
    root: &Path,
    base: Option<&str>,
    protected: &[String],
) -> Result<Vec<ReviewFile>, WorkspaceError> {
    review_changes_summary(git, root, base, protected).map(|summary| summary.files)
}

/// Computes a non-mutating summary of eligible changed files in `root` along with
/// partial-budget status, resolved `base_oid`, and `unborn` state.
pub fn review_changes_summary(
    git: &GitBinary,
    root: &Path,
    base: Option<&str>,
    protected: &[String],
) -> Result<ReviewChanges, WorkspaceError> {
    let work_tree = work_tree_of(root)?;
    let git = git.with_work_tree(work_tree.clone());
    let prefix = repo_rel_prefix(&work_tree, root)?;
    let (base_oid, diff_base, unborn) = resolve_review_base(&git, &work_tree, base)?;

    let (candidates, mut partial) =
        collect_review_candidates(&git, &work_tree, root, &prefix, &diff_base, protected)?;

    let mut files = Vec::with_capacity(candidates.len());
    let mut total_bytes_read = 0usize;

    for cand in candidates {
        if cand.kind == ReviewFileKind::Conflicted {
            files.push(ReviewFile {
                path: cand.path,
                old_path: cand.old_path,
                kind: ReviewFileKind::Conflicted,
                untracked: false,
                index_only: false,
                added_lines: None,
                removed_lines: None,
                unavailable: Some(ReviewUnavailableReason::Conflicted),
            });
            continue;
        }

        if total_bytes_read >= MAX_REVIEW_TOTAL_BYTES {
            partial = true;
            break;
        }

        let base_repo_rel = cand
            .old_repo_rel
            .as_deref()
            .unwrap_or(cand.repo_rel.as_str());
        let base_read = if cand.untracked || unborn {
            BlobRead::Missing
        } else {
            read_base_blob_checked(&git, &work_tree, &diff_base, base_repo_rel)?
        };
        let target_read = if cand.index_only {
            read_index_blob_checked(&git, &work_tree, &cand.repo_rel)?
        } else {
            read_working_file_checked(root, &cand.path)?
        };

        if matches!(base_read, BlobRead::Symlink) || matches!(target_read, BlobRead::Symlink) {
            continue;
        }

        let mut file_bytes = 0usize;
        if let BlobRead::Bytes(ref b) = base_read {
            file_bytes = file_bytes.saturating_add(b.len());
        }
        if let BlobRead::Bytes(ref b) = target_read {
            file_bytes = file_bytes.saturating_add(b.len());
        }
        total_bytes_read = total_bytes_read.saturating_add(file_bytes);

        let (added_lines, removed_lines, unavailable) =
            match classify_pair(&cand.path, cand.kind, base_read, target_read, false) {
                ClassifiedPair::Text { added, removed, .. } => (Some(added), Some(removed), None),
                ClassifiedPair::Unavailable(reason) => (None, None, Some(reason)),
            };

        files.push(ReviewFile {
            path: cand.path,
            old_path: cand.old_path,
            kind: cand.kind,
            untracked: cand.untracked,
            index_only: cand.index_only,
            added_lines,
            removed_lines,
            unavailable,
        });
    }

    Ok(ReviewChanges {
        files,
        partial,
        base_oid,
        unborn,
    })
}

/// Computes inline diff hunks for a single `path` validated against a fresh
/// [`review_changes_summary`] pass.
pub fn review_detail(
    git: &GitBinary,
    root: &Path,
    base: Option<&str>,
    protected: &[String],
    path: &str,
) -> Result<WorkspaceFileDiff, WorkspaceError> {
    if !is_eligible_rel(path, protected) {
        return Err(WorkspaceError::Unsupported(format!(
            "refusing to read protected or unsafe path '{path}'"
        )));
    }
    check_no_symlink_inside(root, path)?;

    let work_tree = work_tree_of(root)?;
    let git = git.with_work_tree(work_tree.clone());
    let prefix = repo_rel_prefix(&work_tree, root)?;
    let (_base_oid, diff_base, unborn) = resolve_review_base(&git, &work_tree, base)?;

    let (candidates, _partial) =
        collect_review_candidates(&git, &work_tree, root, &prefix, &diff_base, protected)?;
    let Some(cand) = candidates.into_iter().find(|c| c.path == path) else {
        return Err(WorkspaceError::Unsupported(format!(
            "path '{path}' is not in the current eligible review changes"
        )));
    };
    if cand.kind == ReviewFileKind::Conflicted {
        return Err(WorkspaceError::Conflict(format!(
            "path '{path}' has merge conflicts"
        )));
    }

    let base_repo_rel = cand
        .old_repo_rel
        .as_deref()
        .unwrap_or(cand.repo_rel.as_str());
    let base_read = if cand.untracked || unborn {
        BlobRead::Missing
    } else {
        read_base_blob_checked(&git, &work_tree, &diff_base, base_repo_rel)?
    };
    let target_read = if cand.index_only {
        read_index_blob_checked(&git, &work_tree, &cand.repo_rel)?
    } else {
        read_working_file_checked(root, &cand.path)?
    };

    if matches!(base_read, BlobRead::Symlink) || matches!(target_read, BlobRead::Symlink) {
        return Err(WorkspaceError::Unsupported(format!(
            "refusing symlink or junction in path '{path}'"
        )));
    }

    match classify_pair(&cand.path, cand.kind, base_read, target_read, true) {
        ClassifiedPair::Text { status, hunks, .. } => Ok(WorkspaceFileDiff {
            path: cand.path,
            status,
            hunks,
        }),
        ClassifiedPair::Unavailable(reason) => Err(WorkspaceError::Unsupported(format!(
            "diff unavailable for '{path}': {reason:?}"
        ))),
    }
}

pub(crate) struct ReviewCandidate {
    pub(crate) path: String,
    pub(crate) repo_rel: String,
    pub(crate) old_path: Option<String>,
    pub(crate) old_repo_rel: Option<String>,
    pub(crate) kind: ReviewFileKind,
    pub(crate) untracked: bool,
    pub(crate) index_only: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum NameStatusKind {
    Added,
    Modified,
    Deleted,
    Renamed { old_repo_rel: String },
    Conflicted,
}

pub(crate) enum BlobRead {
    Missing,
    Symlink,
    Oversized,
    Unreadable,
    Bytes(Vec<u8>),
}

pub(crate) enum ClassifiedPair {
    Text {
        status: WorkspaceFileDiffStatus,
        added: u32,
        removed: u32,
        hunks: Vec<WorkspaceDiffHunk>,
    },
    Unavailable(ReviewUnavailableReason),
}

pub(crate) fn classify_pair(
    rel: &str,
    kind: ReviewFileKind,
    base_read: BlobRead,
    target_read: BlobRead,
    keep_hunks: bool,
) -> ClassifiedPair {
    match (&base_read, &target_read) {
        (BlobRead::Oversized, _) | (_, BlobRead::Oversized) => {
            return ClassifiedPair::Unavailable(ReviewUnavailableReason::Oversized);
        }
        (BlobRead::Unreadable, _) | (_, BlobRead::Unreadable) => {
            return ClassifiedPair::Unavailable(ReviewUnavailableReason::MissingOrUnreadable);
        }
        _ => {}
    }

    let (status, base_bytes, target_bytes) = match (base_read, target_read) {
        (BlobRead::Missing, BlobRead::Bytes(wt)) => {
            (WorkspaceFileDiffStatus::Added, None, Some(wt))
        }
        (BlobRead::Bytes(base), BlobRead::Missing) => {
            (WorkspaceFileDiffStatus::Deleted, Some(base), None)
        }
        (BlobRead::Bytes(base), BlobRead::Bytes(wt)) => {
            let status = match kind {
                ReviewFileKind::Added => WorkspaceFileDiffStatus::Added,
                ReviewFileKind::Deleted => WorkspaceFileDiffStatus::Deleted,
                ReviewFileKind::Modified | ReviewFileKind::Renamed | ReviewFileKind::Conflicted => {
                    WorkspaceFileDiffStatus::Modified
                }
            };
            (status, Some(base), Some(wt))
        }
        _ => {
            return ClassifiedPair::Unavailable(ReviewUnavailableReason::MissingOrUnreadable);
        }
    };

    if base_bytes.as_deref().is_some_and(|b| b.contains(&0))
        || target_bytes.as_deref().is_some_and(|b| b.contains(&0))
    {
        return ClassifiedPair::Unavailable(ReviewUnavailableReason::Binary);
    }

    let base_str = match base_bytes {
        Some(b) => match String::from_utf8(b) {
            Ok(s) => s,
            Err(_) => {
                return ClassifiedPair::Unavailable(ReviewUnavailableReason::UnsupportedText);
            }
        },
        None => String::new(),
    };
    let target_str = match target_bytes {
        Some(b) => match String::from_utf8(b) {
            Ok(s) => s,
            Err(_) => {
                return ClassifiedPair::Unavailable(ReviewUnavailableReason::UnsupportedText);
            }
        },
        None => String::new(),
    };

    let base_norm = base_str.replace("\r\n", "\n");
    let target_norm = target_str.replace("\r\n", "\n");
    let hunks = build_hunks(rel, status, &base_norm, &target_norm);

    let mut added = 0u32;
    let mut removed = 0u32;
    for h in &hunks {
        for l in &h.lines {
            match l.kind {
                WorkspaceDiffLineKind::Add => added = added.saturating_add(1),
                WorkspaceDiffLineKind::Remove => removed = removed.saturating_add(1),
                WorkspaceDiffLineKind::Context => {}
            }
        }
    }

    ClassifiedPair::Text {
        status,
        added,
        removed,
        hunks: if keep_hunks { hunks } else { Vec::new() },
    }
}

fn resolve_review_base(
    git: &GitBinary,
    work_tree: &Path,
    base: Option<&str>,
) -> Result<(Option<String>, String, bool), WorkspaceError> {
    if let Some(requested) = base {
        let oid = try_rev_parse_commit(git, work_tree, requested)?.ok_or_else(|| {
            WorkspaceError::Git {
                command: "rev-parse".to_string(),
                detail: format!("commit '{requested}' not found"),
            }
        })?;
        return Ok((Some(oid.clone()), oid, false));
    }
    match try_rev_parse_commit(git, work_tree, "HEAD")? {
        Some(oid) => Ok((Some(oid.clone()), oid, false)),
        None => Ok((None, EMPTY_TREE_OID.to_string(), true)),
    }
}

pub(crate) fn repo_rel_prefix(work_tree: &Path, root: &Path) -> Result<String, WorkspaceError> {
    let real_wt =
        std::fs::canonicalize(work_tree).map_err(|err| WorkspaceError::io(work_tree, err))?;
    let real_root = std::fs::canonicalize(root).map_err(|err| WorkspaceError::io(root, err))?;
    let rel = real_root.strip_prefix(&real_wt).map_err(|_| {
        WorkspaceError::Unsupported("workspace root is outside repository work tree".to_string())
    })?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            parts.push(part.to_string_lossy().into_owned());
        }
    }
    Ok(parts.join("/"))
}

fn to_root_rel(repo_rel: &str, prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return Some(repo_rel.to_string());
    }
    let with_slash = format!("{prefix}/");
    repo_rel.strip_prefix(&with_slash).map(str::to_string)
}

pub(crate) fn is_eligible_rel(rel: &str, protected: &[String]) -> bool {
    is_safe_rel_path(rel)
        && !is_excluded_diff_path(rel)
        && !protected.iter().any(|g| matches_protected_glob(g, rel))
}

fn collect_review_candidates(
    git: &GitBinary,
    work_tree: &Path,
    root: &Path,
    prefix: &str,
    diff_base: &str,
    protected: &[String],
) -> Result<(Vec<ReviewCandidate>, bool), WorkspaceError> {
    let conflicts_out = git.run_in_repo(
        work_tree,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "-uall",
            "--ignore-submodules=all",
        ],
    )?;
    let conflicts = parse_porcelain_conflicts_z(&conflicts_out);

    let net_out = git.run_in_repo(
        work_tree,
        [
            "diff",
            "--name-status",
            "-z",
            "-M",
            "--ignore-submodules=all",
            diff_base,
        ],
    )?;
    let net_entries = parse_name_status_z(&net_out);

    let staged_out = git.run_in_repo(
        work_tree,
        [
            "diff",
            "--cached",
            "--name-status",
            "-z",
            "-M",
            "--ignore-submodules=all",
            diff_base,
        ],
    )?;
    let staged_entries = parse_name_status_z(&staged_out);

    let untracked_out = git.run_in_repo(
        work_tree,
        ["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let untracked_paths: Vec<String> = untracked_out
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8_lossy(b).replace('\\', "/"))
        .filter(|p| !p.is_empty() && !p.ends_with('/'))
        .collect();

    // Keyed by root-relative path so each file appears at most once.
    let mut by_path: BTreeMap<String, ReviewCandidate> = BTreeMap::new();
    let mut net_repo_paths: BTreeSet<String> = BTreeSet::new();

    // 1. Conflicts take precedence over net/staged status.
    for repo_rel in &conflicts {
        let Some(root_rel) = to_root_rel(repo_rel, prefix) else {
            continue;
        };
        if !is_eligible_rel(&root_rel, protected)
            || check_no_symlink_inside(root, &root_rel).is_err()
        {
            continue;
        }
        net_repo_paths.insert(repo_rel.clone());
        by_path.insert(
            root_rel.clone(),
            ReviewCandidate {
                path: root_rel,
                repo_rel: repo_rel.clone(),
                old_path: None,
                old_repo_rel: None,
                kind: ReviewFileKind::Conflicted,
                untracked: false,
                index_only: false,
            },
        );
    }

    // 2. Net diff (base -> working tree).
    for (repo_rel, status_kind) in net_entries {
        net_repo_paths.insert(repo_rel.clone());
        if let NameStatusKind::Renamed { ref old_repo_rel } = status_kind {
            net_repo_paths.insert(old_repo_rel.clone());
        }
        if conflicts.contains(&repo_rel) {
            continue;
        }
        if let Some(cand) = build_review_candidate(
            Some(root),
            prefix,
            repo_rel,
            status_kind,
            false,
            false,
            protected,
        ) {
            by_path.entry(cand.path.clone()).or_insert(cand);
        }
    }

    // 3. Staged diff (base -> index) for paths not already present in net diff.
    for (repo_rel, status_kind) in staged_entries {
        if net_repo_paths.contains(&repo_rel) {
            continue;
        }
        if let NameStatusKind::Renamed { ref old_repo_rel } = status_kind
            && net_repo_paths.contains(old_repo_rel)
        {
            continue;
        }
        if let Some(cand) = build_review_candidate(
            Some(root),
            prefix,
            repo_rel,
            status_kind,
            false,
            true,
            protected,
        ) {
            by_path.entry(cand.path.clone()).or_insert(cand);
        }
    }

    // 4. Untracked non-ignored files.
    for repo_rel in untracked_paths {
        if net_repo_paths.contains(&repo_rel) {
            continue;
        }
        if let Some(cand) = build_review_candidate(
            Some(root),
            prefix,
            repo_rel,
            NameStatusKind::Added,
            true,
            false,
            protected,
        ) {
            by_path.entry(cand.path.clone()).or_insert(cand);
        }
    }

    let mut partial = false;
    let mut out: Vec<ReviewCandidate> = by_path.into_values().collect();
    if out.len() > MAX_REVIEW_FILES {
        out.truncate(MAX_REVIEW_FILES);
        partial = true;
    }

    Ok((out, partial))
}

pub(crate) fn build_review_candidate(
    root: Option<&Path>,
    prefix: &str,
    repo_rel: String,
    status_kind: NameStatusKind,
    untracked: bool,
    index_only: bool,
    protected: &[String],
) -> Option<ReviewCandidate> {
    let root_rel = to_root_rel(&repo_rel, prefix)?;
    if !is_eligible_rel(&root_rel, protected)
        || root.is_some_and(|r| check_no_symlink_inside(r, &root_rel).is_err())
    {
        return None;
    }

    match status_kind {
        NameStatusKind::Added => Some(ReviewCandidate {
            path: root_rel,
            repo_rel,
            old_path: None,
            old_repo_rel: None,
            kind: ReviewFileKind::Added,
            untracked,
            index_only,
        }),
        NameStatusKind::Modified => Some(ReviewCandidate {
            path: root_rel,
            repo_rel,
            old_path: None,
            old_repo_rel: None,
            kind: ReviewFileKind::Modified,
            untracked,
            index_only,
        }),
        NameStatusKind::Deleted => Some(ReviewCandidate {
            path: root_rel,
            repo_rel,
            old_path: None,
            old_repo_rel: None,
            kind: ReviewFileKind::Deleted,
            untracked,
            index_only,
        }),
        NameStatusKind::Conflicted => Some(ReviewCandidate {
            path: root_rel,
            repo_rel,
            old_path: None,
            old_repo_rel: None,
            kind: ReviewFileKind::Conflicted,
            untracked: false,
            index_only: false,
        }),
        NameStatusKind::Renamed { old_repo_rel } => {
            // Check BOTH rename endpoints before exposing or reading either one.
            if let Some(old_root_rel) = to_root_rel(&old_repo_rel, prefix) {
                if !is_eligible_rel(&old_root_rel, protected)
                    || root.is_some_and(|r| check_no_symlink_inside(r, &old_root_rel).is_err())
                {
                    return None;
                }
                Some(ReviewCandidate {
                    path: root_rel,
                    repo_rel,
                    old_path: Some(old_root_rel),
                    old_repo_rel: Some(old_repo_rel),
                    kind: ReviewFileKind::Renamed,
                    untracked,
                    index_only,
                })
            } else {
                // Old path lives outside this subdirectory root. Exclude if protected.
                if !is_eligible_rel(&old_repo_rel, protected) {
                    return None;
                }
                Some(ReviewCandidate {
                    path: root_rel,
                    repo_rel,
                    old_path: None,
                    old_repo_rel: None,
                    kind: ReviewFileKind::Added,
                    untracked,
                    index_only,
                })
            }
        }
    }
}

fn parse_porcelain_conflicts_z(bytes: &[u8]) -> BTreeSet<String> {
    let mut conflicts = BTreeSet::new();
    let mut entries = bytes.split(|b| *b == 0);
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        let is_rename_or_copy = matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C');
        let is_conflict =
            x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D');
        let rel = String::from_utf8_lossy(&entry[3..]).replace('\\', "/");
        if is_conflict && !rel.is_empty() && !rel.ends_with('/') {
            conflicts.insert(rel);
        }
        if is_rename_or_copy {
            let _ = entries.next();
        }
    }
    conflicts
}

fn parse_name_status_z(bytes: &[u8]) -> Vec<(String, NameStatusKind)> {
    let mut out = Vec::new();
    let mut parts = bytes.split(|b| *b == 0);
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let code = status_bytes[0];
        match code {
            b'R' => {
                let (Some(old_b), Some(new_b)) = (parts.next(), parts.next()) else {
                    break;
                };
                let old_repo_rel = String::from_utf8_lossy(old_b).replace('\\', "/");
                let new_repo_rel = String::from_utf8_lossy(new_b).replace('\\', "/");
                if !new_repo_rel.is_empty() && !new_repo_rel.ends_with('/') {
                    out.push((new_repo_rel, NameStatusKind::Renamed { old_repo_rel }));
                }
            }
            b'C' => {
                let (Some(_old_b), Some(new_b)) = (parts.next(), parts.next()) else {
                    break;
                };
                let new_repo_rel = String::from_utf8_lossy(new_b).replace('\\', "/");
                if !new_repo_rel.is_empty() && !new_repo_rel.ends_with('/') {
                    out.push((new_repo_rel, NameStatusKind::Added));
                }
            }
            b'A' => {
                if let Some(p) = parts.next() {
                    let rel = String::from_utf8_lossy(p).replace('\\', "/");
                    if !rel.is_empty() && !rel.ends_with('/') {
                        out.push((rel, NameStatusKind::Added));
                    }
                }
            }
            b'D' => {
                if let Some(p) = parts.next() {
                    let rel = String::from_utf8_lossy(p).replace('\\', "/");
                    if !rel.is_empty() && !rel.ends_with('/') {
                        out.push((rel, NameStatusKind::Deleted));
                    }
                }
            }
            b'U' => {
                if let Some(p) = parts.next() {
                    let rel = String::from_utf8_lossy(p).replace('\\', "/");
                    if !rel.is_empty() && !rel.ends_with('/') {
                        out.push((rel, NameStatusKind::Conflicted));
                    }
                }
            }
            _ => {
                if let Some(p) = parts.next() {
                    let rel = String::from_utf8_lossy(p).replace('\\', "/");
                    if !rel.is_empty() && !rel.ends_with('/') {
                        out.push((rel, NameStatusKind::Modified));
                    }
                }
            }
        }
    }
    out
}

fn read_base_blob_checked(
    git: &GitBinary,
    work_tree: &Path,
    base_oid: &str,
    repo_rel: &str,
) -> Result<BlobRead, WorkspaceError> {
    let entry = git.run_in_repo(
        work_tree,
        ["ls-tree", "-z", "--full-tree", base_oid, "--", repo_rel],
    )?;
    let entry = String::from_utf8_lossy(&entry);
    let mut fields = entry.split([' ', '\t']);
    let (Some(mode), Some(obj_type), Some(oid)) = (fields.next(), fields.next(), fields.next())
    else {
        return Ok(BlobRead::Missing);
    };
    if mode == "120000" {
        return Ok(BlobRead::Symlink);
    }
    if obj_type != "blob" {
        return Ok(BlobRead::Missing);
    }
    read_git_blob_limited(git, work_tree, oid)
}

fn read_index_blob_checked(
    git: &GitBinary,
    work_tree: &Path,
    repo_rel: &str,
) -> Result<BlobRead, WorkspaceError> {
    let entry = git.run_in_repo(work_tree, ["ls-files", "--stage", "-z", "--", repo_rel])?;
    let entry = String::from_utf8_lossy(&entry);
    for rec in entry.split('\0') {
        if rec.is_empty() {
            continue;
        }
        let Some((meta, _path)) = rec.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let (Some(mode), Some(oid), Some(stage)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if stage != "0" {
            continue;
        }
        if mode == "120000" {
            return Ok(BlobRead::Symlink);
        }
        if mode == "160000" {
            return Ok(BlobRead::Missing);
        }
        return read_git_blob_limited(git, work_tree, oid);
    }
    Ok(BlobRead::Missing)
}

fn read_git_blob_limited(
    git: &GitBinary,
    work_tree: &Path,
    oid: &str,
) -> Result<BlobRead, WorkspaceError> {
    let args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(oid),
    ];
    let (bytes, cut) = git.run_in_repo_limited(work_tree, &args, MAX_REVIEW_FILE_BYTES)?;
    if cut {
        Ok(BlobRead::Oversized)
    } else {
        Ok(BlobRead::Bytes(bytes))
    }
}

fn read_working_file_checked(root: &Path, rel: &str) -> Result<BlobRead, WorkspaceError> {
    let full = root.join(Path::new(rel));
    let meta = match std::fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(err) if is_absent(&err) => return Ok(BlobRead::Missing),
        Err(_) => return Ok(BlobRead::Unreadable),
    };
    if is_link(&meta) {
        return Ok(BlobRead::Symlink);
    }
    if meta.is_dir() {
        return Ok(BlobRead::Missing);
    }
    if meta.len() > MAX_REVIEW_FILE_BYTES as u64 {
        return Ok(BlobRead::Oversized);
    }
    match std::fs::read(&full) {
        Ok(bytes) => {
            if bytes.len() > MAX_REVIEW_FILE_BYTES {
                Ok(BlobRead::Oversized)
            } else {
                Ok(BlobRead::Bytes(bytes))
            }
        }
        Err(err) if is_absent(&err) => Ok(BlobRead::Missing),
        Err(_) => Ok(BlobRead::Unreadable),
    }
}

/// Applies only the hunks whose IDs appear in `selected_hunk_ids` from `diffs`
/// onto `target_root`.
///
/// Validation and buffer construction run completely in memory before any file
/// is modified on disk; any conflict returns [`WorkspaceError::Conflict`] with
/// `target_root` untouched. Disk write failures roll back all previously touched
/// files from in-memory backups.
pub fn apply_selected_hunks(
    target_root: &Path,
    worktree_root: &Path,
    diffs: &[WorkspaceFileDiff],
    selected_hunk_ids: &HashSet<String>,
) -> Result<ApplyReport, WorkspaceError> {
    if selected_hunk_ids.is_empty() {
        return Ok(ApplyReport {
            applied_files: Vec::new(),
            applied_hunks: 0,
        });
    }

    let mut planned: Vec<PlannedOp> = Vec::new();
    let mut applied_files = Vec::new();
    let mut applied_hunks = 0usize;

    // Phase 1: Validate every selected file/hunk and build target buffers in memory.
    for diff in diffs {
        let selected: Vec<&WorkspaceDiffHunk> = diff
            .hunks
            .iter()
            .filter(|h| selected_hunk_ids.contains(&h.id))
            .collect();
        if selected.is_empty() {
            continue;
        }

        if !is_safe_rel_path(&diff.path) || is_excluded_diff_path(&diff.path) {
            return Err(WorkspaceError::Unsupported(format!(
                "refusing to apply diff for protected or unsafe path '{}'",
                diff.path
            )));
        }
        check_no_symlink_inside(target_root, &diff.path)?;
        if matches!(diff.status, WorkspaceFileDiffStatus::Added) {
            check_no_symlink_inside(worktree_root, &diff.path)?;
        }

        let target_path = target_root.join(Path::new(&diff.path));
        match diff.status {
            WorkspaceFileDiffStatus::Added => {
                if std::fs::symlink_metadata(&target_path).is_ok() {
                    return Err(WorkspaceError::Conflict(format!(
                        "cannot add '{}': file already exists in target checkout",
                        diff.path
                    )));
                }
                let src_path = worktree_root.join(Path::new(&diff.path));
                let bytes = std::fs::read(&src_path).map_err(|err| {
                    WorkspaceError::Conflict(format!(
                        "cannot read added file '{}' from worktree: {err}",
                        diff.path
                    ))
                })?;
                planned.push(PlannedOp::Write {
                    path: target_path,
                    rel: diff.path.clone(),
                    backup: None,
                    new_bytes: bytes,
                });
            }
            WorkspaceFileDiffStatus::Deleted => {
                let orig = std::fs::read(&target_path).map_err(|_| {
                    WorkspaceError::Conflict(format!(
                        "cannot delete '{}': file is missing in target checkout",
                        diff.path
                    ))
                })?;
                let orig_text = String::from_utf8(orig.clone()).map_err(|_| {
                    WorkspaceError::Conflict(format!(
                        "cannot delete '{}': target file is not valid UTF-8",
                        diff.path
                    ))
                })?;
                let orig_norm = orig_text.replace("\r\n", "\n");
                let (orig_lines, _) = split_lines_preserving_trailing(&orig_norm);
                let expected_removed: Vec<&str> = selected
                    .iter()
                    .flat_map(|h| h.lines.iter())
                    .filter(|l| l.kind != WorkspaceDiffLineKind::Add)
                    .map(|l| l.content.as_str())
                    .collect();
                if orig_lines.as_slice() != expected_removed.as_slice() {
                    return Err(WorkspaceError::Conflict(format!(
                        "cannot delete '{}': target file contents diverged",
                        diff.path
                    )));
                }
                planned.push(PlannedOp::Delete {
                    path: target_path,
                    rel: diff.path.clone(),
                    backup: orig,
                });
            }
            WorkspaceFileDiffStatus::Modified => {
                let orig = std::fs::read(&target_path).map_err(|_| {
                    WorkspaceError::Conflict(format!(
                        "cannot modify '{}': file is missing in target checkout",
                        diff.path
                    ))
                })?;
                let orig_text = String::from_utf8(orig.clone()).map_err(|_| {
                    WorkspaceError::Conflict(format!(
                        "cannot modify '{}': target file is not valid UTF-8",
                        diff.path
                    ))
                })?;
                let mut endings: Vec<_> = orig_text
                    .split_inclusive('\n')
                    .map(|line| if line.ends_with("\r\n") { "\r\n" } else { "\n" })
                    .collect();
                let orig_norm = orig_text.replace("\r\n", "\n");
                let (mut lines, trailing_nl) = split_lines_preserving_trailing(&orig_norm);
                let mut line_offset: isize = 0;

                for hunk in &diff.hunks {
                    let expected_old: Vec<&str> = hunk
                        .lines
                        .iter()
                        .filter(|l| l.kind != WorkspaceDiffLineKind::Add)
                        .map(|l| l.content.as_str())
                        .collect();
                    let replacement_new: Vec<String> = hunk
                        .lines
                        .iter()
                        .filter(|l| l.kind != WorkspaceDiffLineKind::Remove)
                        .map(|l| l.content.clone())
                        .collect();
                    if !selected_hunk_ids.contains(&hunk.id) {
                        // Moves the hunks after it, if it was applied before.
                        let start = usize::try_from(
                            (hunk.old_start.saturating_sub(1) as isize) + line_offset,
                        );
                        let found = start.ok().and_then(|start| lines.get(start..));
                        if found.is_some_and(|found| {
                            found.starts_with(&replacement_new)
                                && !expected_old
                                    .iter()
                                    .eq(found.iter().take(expected_old.len()))
                        }) {
                            line_offset +=
                                (replacement_new.len() as isize) - (expected_old.len() as isize);
                        }
                        continue;
                    }

                    let base_idx = hunk.old_start.saturating_sub(1);
                    let shifted = (base_idx as isize) + line_offset;
                    let Ok(start_idx) = usize::try_from(shifted) else {
                        return Err(WorkspaceError::Conflict(format!(
                            "hunk '{}' in '{}' shifted before start of file",
                            hunk.id, diff.path
                        )));
                    };
                    let end_idx = start_idx.saturating_add(expected_old.len());
                    if end_idx > lines.len() {
                        return Err(WorkspaceError::Conflict(format!(
                            "hunk '{}' in '{}' extends past end of target file",
                            hunk.id, diff.path
                        )));
                    }
                    let current_slice: Vec<&str> = lines[start_idx..end_idx]
                        .iter()
                        .map(String::as_str)
                        .collect();
                    if current_slice != expected_old {
                        return Err(WorkspaceError::Conflict(format!(
                            "context mismatch applying hunk '{}' in '{}'",
                            hunk.id, diff.path
                        )));
                    }

                    let was_at_end = end_idx == lines.len();
                    // With less context than usual, the hunk reached the end of the file it was
                    // made for. Elsewhere it does not belong, or it was applied before.
                    let context_after = hunk
                        .lines
                        .iter()
                        .rev()
                        .take_while(|l| l.kind == WorkspaceDiffLineKind::Context)
                        .count();
                    if context_after < CONTEXT_RADIUS && !was_at_end {
                        return Err(WorkspaceError::Conflict(format!(
                            "hunk '{}' in '{}' belongs at the end of the file, but the target has more lines there; it may already be applied",
                            hunk.id, diff.path
                        )));
                    }
                    // Context lines retain their exact terminators, even across insertions.
                    let mut old = start_idx;
                    let mut added = Vec::with_capacity(replacement_new.len());
                    for line in &hunk.lines {
                        match line.kind {
                            WorkspaceDiffLineKind::Context => {
                                added.push(endings[old]);
                                old += 1;
                            }
                            WorkspaceDiffLineKind::Remove => old += 1,
                            WorkspaceDiffLineKind::Add => added
                                .push(endings.get(old.saturating_sub(1)).copied().unwrap_or("\n")),
                        }
                    }
                    endings.splice(start_idx..end_idx, added);
                    lines.splice(start_idx..end_idx, replacement_new.iter().cloned());
                    line_offset += (replacement_new.len() as isize) - (expected_old.len() as isize);
                }

                let mut joined = String::new();
                for (idx, line) in lines.iter().enumerate() {
                    joined.push_str(line);
                    if trailing_nl || idx + 1 < lines.len() {
                        joined.push_str(endings[idx]);
                    }
                }
                planned.push(PlannedOp::Write {
                    path: target_path,
                    rel: diff.path.clone(),
                    backup: Some(orig),
                    new_bytes: joined.into_bytes(),
                });
            }
        }

        applied_files.push(diff.path.clone());
        applied_hunks += selected.len();
    }

    // Phase 2: Commit planned operations to disk with rollback on any I/O error.
    let mut completed: Vec<&PlannedOp> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    for op in &planned {
        let res = match op {
            PlannedOp::Write {
                path, new_bytes, ..
            } => {
                if let Some(parent) = path.parent()
                    && !parent.exists()
                {
                    if let Err(err) = std::fs::create_dir_all(parent) {
                        Err(err)
                    } else {
                        created_dirs.push(parent.to_path_buf());
                        write_atomic(path, new_bytes)
                    }
                } else {
                    write_atomic(path, new_bytes)
                }
            }
            PlannedOp::Delete { path, .. } => std::fs::remove_file(path),
        };
        if let Err(err) = res {
            let mut rolled_back = true;
            for done in completed.into_iter().rev() {
                let restore = match done {
                    PlannedOp::Write {
                        path,
                        backup: Some(old),
                        ..
                    } => std::fs::write(path, old),
                    PlannedOp::Write {
                        path, backup: None, ..
                    } => std::fs::remove_file(path),
                    PlannedOp::Delete { path, backup, .. } => std::fs::write(path, backup),
                };
                if restore.is_err() {
                    rolled_back = false;
                }
            }
            for dir in created_dirs.into_iter().rev() {
                let _ = std::fs::remove_dir(dir);
            }
            return Err(WorkspaceError::RestoreFailed {
                path: op.rel().to_string(),
                detail: err.to_string(),
                rolled_back,
                safety_commit: "worktree-diff".to_string(),
            });
        }
        completed.push(op);
    }

    Ok(ApplyReport {
        applied_files,
        applied_hunks,
    })
}

enum PlannedOp {
    Write {
        path: PathBuf,
        rel: String,
        backup: Option<Vec<u8>>,
        new_bytes: Vec<u8>,
    },
    Delete {
        path: PathBuf,
        rel: String,
        backup: Vec<u8>,
    },
}

impl PlannedOp {
    fn rel(&self) -> &str {
        match self {
            Self::Write { rel, .. } | Self::Delete { rel, .. } => rel,
        }
    }
}

fn collect_changed_paths(
    git: &GitBinary,
    worktree_root: &Path,
    base_oid: &str,
) -> Result<Vec<String>, WorkspaceError> {
    let mut set = BTreeSet::new();

    // Tracked changes relative to base_oid.
    let diff_out = git.run_in_repo(
        worktree_root,
        [
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            // Git would run in each submodule with the settings of that repository.
            "--ignore-submodules=all",
            base_oid,
        ],
    )?;
    let mut parts = diff_out.split(|b| *b == 0);
    while let Some(status) = parts.next() {
        if status.is_empty() {
            continue;
        }
        if let Some(path_bytes) = parts.next() {
            let rel = String::from_utf8_lossy(path_bytes).replace('\\', "/");
            if !rel.is_empty() {
                set.insert(rel);
            }
        }
    }

    // Working tree status (captures untracked files too).
    // Staged renames (`R`) and copies (`C`) emit a second NUL-terminated original path token.
    let status_out = git.run_in_repo(
        worktree_root,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "-uall",
            "--ignore-submodules=all",
        ],
    )?;
    let mut entries = status_out.split(|b| *b == 0);
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let is_rename_or_copy = matches!(entry[0], b'R' | b'C') || matches!(entry[1], b'R' | b'C');
        let rel = String::from_utf8_lossy(&entry[3..]).replace('\\', "/");
        // A path with `/` at the end is a repository inside this one, not a file.
        if !rel.is_empty() && !rel.ends_with('/') {
            set.insert(rel);
        }
        if is_rename_or_copy {
            let _ = entries.next();
        }
    }

    Ok(set.into_iter().collect())
}

/// Reads the file `rel` of the base commit, or `None` if there is no file at that path.
fn read_base_blob(
    git: &GitBinary,
    worktree_root: &Path,
    base_oid: &str,
    rel: &str,
) -> Result<Option<Vec<u8>>, WorkspaceError> {
    let entry = git.run_in_repo(
        worktree_root,
        ["ls-tree", "-z", "--full-tree", base_oid, "--", rel],
    )?;
    // `<mode> <type> <id>\t<path>`. The type is `commit` for a submodule.
    let entry = String::from_utf8_lossy(&entry);
    let mut fields = entry.split([' ', '\t']).skip(1);
    let (Some("blob"), Some(oid)) = (fields.next(), fields.next()) else {
        return Ok(None);
    };
    // Unlike `show`, this prints the content as stored and starts no program.
    git.run_in_repo(worktree_root, ["cat-file", "blob", oid])
        .map(Some)
}

fn build_hunks(
    rel: &str,
    status: WorkspaceFileDiffStatus,
    base_norm: &str,
    wt_norm: &str,
) -> Vec<WorkspaceDiffHunk> {
    let diff = TextDiff::from_lines(base_norm, wt_norm);
    let groups = diff.grouped_ops(CONTEXT_RADIUS);
    let mut hunks = Vec::new();

    for group in groups {
        let mut lines = Vec::new();
        let mut old_start = usize::MAX;
        let mut old_end = 0usize;
        let mut new_start = usize::MAX;
        let mut new_end = 0usize;

        for op in group {
            let old_r = op.old_range();
            let new_r = op.new_range();
            old_start = old_start.min(old_r.start);
            old_end = old_end.max(old_r.end);
            new_start = new_start.min(new_r.start);
            new_end = new_end.max(new_r.end);

            for change in diff.iter_changes(&op) {
                let kind = match change.tag() {
                    ChangeTag::Equal => WorkspaceDiffLineKind::Context,
                    ChangeTag::Delete => WorkspaceDiffLineKind::Remove,
                    ChangeTag::Insert => WorkspaceDiffLineKind::Add,
                };
                let content = change.value().trim_end_matches('\n').to_string();
                lines.push(WorkspaceDiffLine { kind, content });
            }
        }

        if old_start == usize::MAX {
            old_start = 0;
        }
        if new_start == usize::MAX {
            new_start = 0;
        }
        let id = hunk_id(rel, status, old_start, &lines);
        hunks.push(WorkspaceDiffHunk {
            id,
            old_start: old_start + 1,
            old_lines: old_end.saturating_sub(old_start),
            new_start: new_start + 1,
            new_lines: new_end.saturating_sub(new_start),
            lines,
        });
    }

    // Ensure empty added or deleted files still produce a selectable hunk.
    if hunks.is_empty()
        && matches!(
            status,
            WorkspaceFileDiffStatus::Added | WorkspaceFileDiffStatus::Deleted
        )
    {
        hunks.push(WorkspaceDiffHunk {
            id: hunk_id(rel, status, 0, &[]),
            old_start: 0,
            old_lines: 0,
            new_start: 0,
            new_lines: 0,
            lines: Vec::new(),
        });
    }

    hunks
}

/// Identifies what the user reviews: the change itself, and where in the original file it is
/// made. Other changes to the file do not alter it.
fn hunk_id(
    rel: &str,
    status: WorkspaceFileDiffStatus,
    old_start: usize,
    lines: &[WorkspaceDiffLine],
) -> String {
    let status = match status {
        WorkspaceFileDiffStatus::Added => b'A',
        WorkspaceFileDiffStatus::Modified => b'M',
        WorkspaceFileDiffStatus::Deleted => b'D',
    };
    let mut hasher = Sha256::new();
    hasher.update(rel.as_bytes());
    hasher.update([0, status]);
    hasher.update((old_start as u64).to_le_bytes());
    for line in lines {
        let tag = match line.kind {
            WorkspaceDiffLineKind::Context => b' ',
            WorkspaceDiffLineKind::Add => b'+',
            WorkspaceDiffLineKind::Remove => b'-',
        };
        hasher.update([tag]);
        hasher.update(line.content.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    // Complete, so that nobody can prepare another hunk with the ID of a reviewed one.
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("{rel}#{hex}")
}

fn split_lines_preserving_trailing(norm: &str) -> (Vec<String>, bool) {
    if norm.is_empty() {
        return (Vec::new(), false);
    }
    let trailing_nl = norm.ends_with('\n');
    let stripped = norm.strip_suffix('\n').unwrap_or(norm);
    let lines = stripped.split('\n').map(str::to_string).collect();
    (lines, trailing_nl)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(".zeal-tmp-{}", uuid::Uuid::new_v4().simple());
    let tmp_path = parent.join(tmp_name);
    let write_res = (|| {
        std::fs::write(&tmp_path, bytes)?;
        std::fs::rename(&tmp_path, path)
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

fn is_safe_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') {
        return false;
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return false;
    }
    path.components().all(|c| matches!(c, Component::Normal(_)))
}

#[cfg(test)]
#[path = "../tests/support/git.rs"]
mod git_support;

#[cfg(test)]
mod tests {
    use super::git_support::run_git;
    use super::*;

    #[test]
    fn a_base_file_is_found_by_its_exact_path_only() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).expect("mkdir");
        run_git(&root, &["init", "-q"]);
        std::fs::write(root.join("a.txt"), "one\n").expect("write");
        std::fs::write(root.join("[a].txt"), "two\n").expect("write");
        run_git(&root, &["add", "-A"]);
        run_git(&root, &["commit", "-qm", "initial"]);
        let git = crate::find_git(None, &root).expect("git");
        let read = |rel| read_base_blob(&git, &root, "HEAD", rel).expect("read");
        assert_eq!(read("a.txt").as_deref(), Some(b"one\n".as_slice()));
        assert_eq!(read("[a].txt").as_deref(), Some(b"two\n".as_slice()));
        // Git gives these a special meaning unless told otherwise.
        for rel in [":a.txt", ":/a.txt", ":(top)a.txt", ":(glob)*"] {
            assert_eq!(read(rel), None, "{rel}");
        }
    }
}
