//! Read-only comparison between a branch and its merge base.

use crate::WorkspaceError;
use crate::diff::{
    BlobRead, ClassifiedPair, MAX_REVIEW_FILE_BYTES, MAX_REVIEW_FILES, MAX_REVIEW_TOTAL_BYTES,
    NameStatusKind, ReviewCandidate, ReviewChanges, ReviewFile, ReviewFileKind,
    ReviewUnavailableReason, WorkspaceFileDiff, build_review_candidate, classify_pair,
    is_eligible_rel, repo_rel_prefix,
};
use crate::git::GitBinary;
use crate::git_view::{default_base, try_rev_parse_commit, work_tree_of};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;

const MAX_BRANCH_CHOICES: usize = 500;
const MAX_REVIEW_NAMES_BYTES: usize = 4 * 1024 * 1024;

/// Two commit OIDs that anchor a branch comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparedRevisions {
    pub merge_base: String,
    pub tip: String,
}

/// Local branch choices and default base discovered from local Git refs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchChoices {
    pub branches: Vec<String>,
    pub partial: bool,
    pub default_base: Option<String>,
    pub current: Option<String>,
}

/// Lists local branches, the current checked-out branch (if not detached), and the default base.
pub fn branch_choices(git: &GitBinary, root: &Path) -> Result<BranchChoices, WorkspaceError> {
    let work_tree = work_tree_of(root)?;
    let git = git.with_work_tree(work_tree.clone());

    let out = git.run_in_repo(
        &work_tree,
        [
            "for-each-ref",
            "--count=501",
            "--format=%(refname)",
            "refs/heads/",
        ],
    )?;

    let mut branches = Vec::new();
    let mut partial = false;
    for raw_line in out.split(|&b| b == b'\n') {
        let trimmed = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(name) = std::str::from_utf8(trimmed) else {
            continue;
        };
        if !name.starts_with("refs/heads/") {
            continue;
        }
        if branches.len() == MAX_BRANCH_CHOICES {
            partial = true;
            break;
        }
        branches.push(name.to_string());
    }

    let current = git
        .run_in_repo_optional(&work_tree, ["symbolic-ref", "-q", "HEAD"])?
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("refs/heads/"));

    let default_base = default_base(&git, &work_tree)?.map(|(refname, _)| refname);

    Ok(BranchChoices {
        branches,
        partial,
        default_base,
        current,
    })
}

/// Resolves `branch` (or `HEAD` when `None`) and `base` to their merge base and tip commit OIDs.
pub fn resolve_comparison(
    git: &GitBinary,
    root: &Path,
    branch: Option<&str>,
    base: &str,
) -> Result<ComparedRevisions, WorkspaceError> {
    let work_tree = work_tree_of(root)?;
    let git = git.with_work_tree(work_tree.clone());

    let base_oid = resolve_trusted_ref(&git, &work_tree, base)?;
    let tip_oid = match branch {
        Some(name) => resolve_trusted_ref(&git, &work_tree, name)?,
        None => try_rev_parse_commit(&git, &work_tree, "HEAD")?.ok_or_else(|| {
            WorkspaceError::Unsupported("This branch has no commits yet.".to_string())
        })?,
    };

    let merge_base_out =
        git.run_in_repo_optional(&work_tree, ["merge-base", &base_oid, &tip_oid])?;
    let Some(mb_bytes) = merge_base_out else {
        let is_shallow = git
            .run_in_repo_optional(&work_tree, ["rev-parse", "--is-shallow-repository"])?
            .is_some_and(|b| String::from_utf8_lossy(&b).trim() == "true");
        let msg = if is_shallow {
            "This clone has incomplete history, so the common commit is not available."
        } else {
            "These branches share no history."
        };
        return Err(WorkspaceError::Unsupported(msg.to_string()));
    };
    let merge_base = String::from_utf8_lossy(&mb_bytes).trim().to_string();
    if merge_base.is_empty() {
        return Err(WorkspaceError::Unsupported(
            "These branches share no history.".to_string(),
        ));
    }

    Ok(ComparedRevisions {
        merge_base,
        tip: tip_oid,
    })
}

/// Computes a non-mutating summary of committed changes between `revisions.merge_base` and
/// `revisions.tip`.
pub fn compare_summary(
    git: &GitBinary,
    root: &Path,
    revisions: &ComparedRevisions,
    protected: &[String],
) -> Result<ReviewChanges, WorkspaceError> {
    let work_tree = work_tree_of(root)?;
    let git = git.with_work_tree(work_tree.clone());
    let prefix = repo_rel_prefix(&work_tree, root)?;
    let (merge_base, tip) = validate_revisions(&git, &work_tree, revisions)?;

    let (entries, mut partial) =
        collect_branch_entries(&git, &work_tree, &prefix, &merge_base, &tip, protected)?;

    let (kept_count, blobs, budget_partial) =
        load_blobs_for_entries(&git, &work_tree, &entries, true)?;
    if budget_partial {
        partial = true;
    }

    let mut files = Vec::with_capacity(kept_count);
    for entry in entries.into_iter().take(kept_count) {
        if entry.is_symlink {
            files.push(ReviewFile {
                path: entry.cand.path,
                old_path: entry.cand.old_path,
                kind: entry.cand.kind,
                untracked: false,
                index_only: false,
                added_lines: None,
                removed_lines: None,
                unavailable: Some(ReviewUnavailableReason::UnsupportedText),
            });
            continue;
        }

        let base_read = lookup_blob_read(entry.old_oid.as_deref(), &blobs);
        let target_read = lookup_blob_read(entry.new_oid.as_deref(), &blobs);

        let (added_lines, removed_lines, unavailable) = match classify_pair(
            &entry.cand.path,
            entry.cand.kind,
            base_read,
            target_read,
            false,
        ) {
            ClassifiedPair::Text { added, removed, .. } => (Some(added), Some(removed), None),
            ClassifiedPair::Unavailable(reason) => (None, None, Some(reason)),
        };

        files.push(ReviewFile {
            path: entry.cand.path,
            old_path: entry.cand.old_path,
            kind: entry.cand.kind,
            untracked: false,
            index_only: false,
            added_lines,
            removed_lines,
            unavailable,
        });
    }

    Ok(ReviewChanges {
        files,
        partial,
        base_oid: Some(merge_base),
        unborn: false,
    })
}

/// Computes inline diff hunks for a single `path` in an earlier branch comparison.
pub fn compare_detail(
    git: &GitBinary,
    root: &Path,
    revisions: &ComparedRevisions,
    protected: &[String],
    path: &str,
) -> Result<(WorkspaceFileDiff, Option<String>), WorkspaceError> {
    if !is_eligible_rel(path, protected) {
        return Err(WorkspaceError::Unsupported(format!(
            "refusing to read protected or unsafe path '{path}'"
        )));
    }

    let work_tree = work_tree_of(root)?;
    let git = git.with_work_tree(work_tree.clone());
    let prefix = repo_rel_prefix(&work_tree, root)?;
    let (merge_base, tip) = validate_revisions(&git, &work_tree, revisions)?;

    let (entries, _partial) =
        collect_branch_entries(&git, &work_tree, &prefix, &merge_base, &tip, protected)?;
    let Some(entry) = entries.into_iter().find(|e| e.cand.path == path) else {
        return Err(WorkspaceError::Unsupported(format!(
            "path '{path}' is not in this branch comparison"
        )));
    };
    if entry.is_symlink {
        return Err(WorkspaceError::Unsupported(format!(
            "diff unavailable for '{path}': {:?}",
            ReviewUnavailableReason::UnsupportedText
        )));
    }

    let single = [entry];
    let (_kept, blobs, _partial) = load_blobs_for_entries(&git, &work_tree, &single, false)?;
    let entry = &single[0];
    let base_read = lookup_blob_read(entry.old_oid.as_deref(), &blobs);
    let target_read = lookup_blob_read(entry.new_oid.as_deref(), &blobs);

    match classify_pair(
        &entry.cand.path,
        entry.cand.kind,
        base_read,
        target_read,
        true,
    ) {
        ClassifiedPair::Text { status, hunks, .. } => Ok((
            WorkspaceFileDiff {
                path: entry.cand.path.clone(),
                status,
                hunks,
            },
            entry.cand.old_path.clone(),
        )),
        ClassifiedPair::Unavailable(reason) => Err(WorkspaceError::Unsupported(format!(
            "diff unavailable for '{path}': {reason:?}"
        ))),
    }
}

struct BranchDiffEntry {
    cand: ReviewCandidate,
    old_oid: Option<String>,
    new_oid: Option<String>,
    is_symlink: bool,
}

fn short_ref_name(full: &str) -> &str {
    full.strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/remotes/"))
        .unwrap_or(full)
}

fn is_allowed_ref_name(name: &str) -> bool {
    name.starts_with("refs/heads/") || name.starts_with("refs/remotes/")
}

fn resolve_trusted_ref(
    git: &GitBinary,
    work_tree: &Path,
    name: &str,
) -> Result<String, WorkspaceError> {
    if !is_allowed_ref_name(name) {
        return Err(WorkspaceError::Unsupported(format!(
            "invalid branch reference '{name}'"
        )));
    }
    let Some(out) =
        git.run_in_repo_optional(work_tree, ["show-ref", "--verify", "--hash", name])?
    else {
        return Err(WorkspaceError::Unsupported(format!(
            "Branch '{}' no longer exists. Choose another.",
            short_ref_name(name)
        )));
    };
    let raw_oid = String::from_utf8_lossy(&out).trim().to_string();
    if !is_valid_oid(&raw_oid) {
        return Err(WorkspaceError::Unsupported(format!(
            "Branch '{}' no longer exists. Choose another.",
            short_ref_name(name)
        )));
    }
    try_rev_parse_commit(git, work_tree, &raw_oid)?.ok_or_else(|| {
        WorkspaceError::Unsupported(format!(
            "Branch '{}' no longer exists. Choose another.",
            short_ref_name(name)
        ))
    })
}

fn is_valid_oid(oid: &str) -> bool {
    (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_zero_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

fn validate_revisions(
    git: &GitBinary,
    work_tree: &Path,
    revisions: &ComparedRevisions,
) -> Result<(String, String), WorkspaceError> {
    if !is_valid_oid(&revisions.merge_base) || !is_valid_oid(&revisions.tip) {
        return Err(WorkspaceError::Unsupported(
            "invalid commit object id".to_string(),
        ));
    }
    let merge_base = try_rev_parse_commit(git, work_tree, &revisions.merge_base)?
        .ok_or_else(|| WorkspaceError::Unsupported("merge-base commit not found".to_string()))?;
    let tip = try_rev_parse_commit(git, work_tree, &revisions.tip)?
        .ok_or_else(|| WorkspaceError::Unsupported("tip commit not found".to_string()))?;
    Ok((merge_base, tip))
}

fn collect_branch_entries(
    git: &GitBinary,
    work_tree: &Path,
    prefix: &str,
    merge_base: &str,
    tip: &str,
    protected: &[String],
) -> Result<(Vec<BranchDiffEntry>, bool), WorkspaceError> {
    let args_with_renames: Vec<OsString> = [
        "diff",
        "--raw",
        "-z",
        "-M",
        "--no-abbrev",
        "--ignore-submodules=all",
        merge_base,
        tip,
        "--",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();

    let (mut raw_out, cut, mut partial) =
        match git.run_in_repo_limited(work_tree, &args_with_renames, MAX_REVIEW_NAMES_BYTES) {
            Ok((out, cut)) => (out, cut, cut),
            Err(_) => {
                // Blobless clones fail rename detection (`-M`) because missing blobs cannot be fetched.
                let args_no_renames: Vec<OsString> = [
                    "diff",
                    "--raw",
                    "-z",
                    "--no-renames",
                    "--no-abbrev",
                    "--ignore-submodules=all",
                    merge_base,
                    tip,
                    "--",
                ]
                .into_iter()
                .map(OsString::from)
                .collect();
                let (out, cut) =
                    git.run_in_repo_limited(work_tree, &args_no_renames, MAX_REVIEW_NAMES_BYTES)?;
                (out, cut, true)
            }
        };

    if cut {
        if let Some(last_nul) = raw_out.iter().rposition(|&b| b == 0) {
            raw_out.truncate(last_nul + 1);
        } else {
            raw_out.clear();
        }
    }

    let mut by_path: BTreeMap<String, BranchDiffEntry> = BTreeMap::new();
    let mut parts = raw_out.split(|&b| b == 0);

    while let Some(header_bytes) = parts.next() {
        if header_bytes.is_empty() {
            continue;
        }
        let Ok(header) = std::str::from_utf8(header_bytes) else {
            continue;
        };
        let Some(rest) = header.strip_prefix(':') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(status)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };

        let status_code = status.as_bytes().first().copied().unwrap_or(b'M');
        let (repo_rel, status_kind, is_copy) = match status_code {
            b'R' => {
                let (Some(old_b), Some(new_b)) = (parts.next(), parts.next()) else {
                    break;
                };
                let old_repo_rel = String::from_utf8_lossy(old_b).replace('\\', "/");
                let new_repo_rel = String::from_utf8_lossy(new_b).replace('\\', "/");
                if new_repo_rel.is_empty() || new_repo_rel.ends_with('/') {
                    continue;
                }
                (
                    new_repo_rel,
                    NameStatusKind::Renamed { old_repo_rel },
                    false,
                )
            }
            b'C' => {
                let (Some(_old_b), Some(new_b)) = (parts.next(), parts.next()) else {
                    break;
                };
                let new_repo_rel = String::from_utf8_lossy(new_b).replace('\\', "/");
                if new_repo_rel.is_empty() || new_repo_rel.ends_with('/') {
                    continue;
                }
                (new_repo_rel, NameStatusKind::Added, true)
            }
            b'A' => {
                let Some(p) = parts.next() else { break };
                let rel = String::from_utf8_lossy(p).replace('\\', "/");
                if rel.is_empty() || rel.ends_with('/') {
                    continue;
                }
                (rel, NameStatusKind::Added, false)
            }
            b'D' => {
                let Some(p) = parts.next() else { break };
                let rel = String::from_utf8_lossy(p).replace('\\', "/");
                if rel.is_empty() || rel.ends_with('/') {
                    continue;
                }
                (rel, NameStatusKind::Deleted, false)
            }
            b'U' => {
                let Some(p) = parts.next() else { break };
                let rel = String::from_utf8_lossy(p).replace('\\', "/");
                if rel.is_empty() || rel.ends_with('/') {
                    continue;
                }
                (rel, NameStatusKind::Conflicted, false)
            }
            _ => {
                let Some(p) = parts.next() else { break };
                let rel = String::from_utf8_lossy(p).replace('\\', "/");
                if rel.is_empty() || rel.ends_with('/') {
                    continue;
                }
                (rel, NameStatusKind::Modified, false)
            }
        };

        // Ignore submodule entries (mode 160000 on both sides, or added/deleted submodule).
        if (old_mode == "160000" && (new_mode == "000000" || new_mode == "160000"))
            || (new_mode == "160000" && old_mode == "000000")
        {
            continue;
        }

        let Some(cand) =
            build_review_candidate(None, prefix, repo_rel, status_kind, false, false, protected)
        else {
            continue;
        };

        // A rename from outside the workspace subfolder becomes `Added` with no `old_path`,
        // and copies (`C`) also treat the old side as missing.
        let treat_old_missing = is_copy || cand.kind == ReviewFileKind::Added;
        let is_symlink = if treat_old_missing {
            new_mode == "120000"
        } else {
            old_mode == "120000" || new_mode == "120000"
        };

        let old_oid = if treat_old_missing || is_zero_oid(old_oid) {
            None
        } else {
            Some(old_oid.to_string())
        };
        let new_oid = if is_zero_oid(new_oid) {
            None
        } else {
            Some(new_oid.to_string())
        };

        by_path.entry(cand.path.clone()).or_insert(BranchDiffEntry {
            cand,
            old_oid,
            new_oid,
            is_symlink,
        });
    }

    let mut entries: Vec<BranchDiffEntry> = by_path.into_values().collect();
    if entries.len() > MAX_REVIEW_FILES {
        entries.truncate(MAX_REVIEW_FILES);
        partial = true;
    }

    Ok((entries, partial))
}

enum CheckedBlob {
    Readable(usize),
    Oversized,
    Unreadable,
}

enum LoadedBlob {
    Bytes(Vec<u8>),
    Oversized,
    Unreadable,
}

fn lookup_blob_read(oid: Option<&str>, blobs: &HashMap<String, LoadedBlob>) -> BlobRead {
    let Some(oid) = oid else {
        return BlobRead::Missing;
    };
    match blobs.get(oid) {
        Some(LoadedBlob::Bytes(bytes)) => BlobRead::Bytes(bytes.clone()),
        Some(LoadedBlob::Oversized) => BlobRead::Oversized,
        Some(LoadedBlob::Unreadable) | None => BlobRead::Unreadable,
    }
}

fn load_blobs_for_entries(
    git: &GitBinary,
    work_tree: &Path,
    entries: &[BranchDiffEntry],
    enforce_total_budget: bool,
) -> Result<(usize, HashMap<String, LoadedBlob>, bool), WorkspaceError> {
    let mut all_oids: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for entry in entries {
        if entry.is_symlink {
            continue;
        }
        for oid in [entry.old_oid.as_deref(), entry.new_oid.as_deref()]
            .into_iter()
            .flatten()
        {
            if seen.insert(oid) {
                all_oids.push(oid);
            }
        }
    }

    if all_oids.is_empty() {
        return Ok((entries.len(), HashMap::new(), false));
    }

    let mut check_input = Vec::with_capacity(all_oids.len() * 41);
    for oid in &all_oids {
        check_input.extend_from_slice(oid.as_bytes());
        check_input.push(b'\n');
    }

    let check_out =
        git.run_in_repo_with_stdin(work_tree, ["cat-file", "--batch-check"], check_input)?;
    let mut checked: HashMap<String, CheckedBlob> = HashMap::with_capacity(all_oids.len());
    for line in check_out.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(line);
        let mut parts = text.split_whitespace();
        let Some(oid) = parts.next() else { continue };
        let Some(kind_or_missing) = parts.next() else {
            continue;
        };
        if kind_or_missing != "blob" {
            checked.insert(oid.to_string(), CheckedBlob::Unreadable);
            continue;
        }
        let size = parts.next().and_then(|s| s.parse::<usize>().ok());
        match size {
            Some(n) if n > MAX_REVIEW_FILE_BYTES => {
                checked.insert(oid.to_string(), CheckedBlob::Oversized);
            }
            Some(n) => {
                checked.insert(oid.to_string(), CheckedBlob::Readable(n));
            }
            None => {
                checked.insert(oid.to_string(), CheckedBlob::Unreadable);
            }
        }
    }

    let mut kept_count = 0usize;
    let mut total_bytes_read = 0usize;
    let mut budget_partial = false;
    let mut to_fetch: Vec<&str> = Vec::new();
    let mut fetch_seen: HashSet<&str> = HashSet::new();
    let mut loaded: HashMap<String, LoadedBlob> = HashMap::new();

    for entry in entries {
        if enforce_total_budget && total_bytes_read >= MAX_REVIEW_TOTAL_BYTES {
            budget_partial = true;
            break;
        }
        kept_count += 1;
        if entry.is_symlink {
            continue;
        }
        for oid in [entry.old_oid.as_deref(), entry.new_oid.as_deref()]
            .into_iter()
            .flatten()
        {
            match checked.get(oid) {
                Some(CheckedBlob::Readable(size)) => {
                    total_bytes_read = total_bytes_read.saturating_add(*size);
                    if fetch_seen.insert(oid) {
                        to_fetch.push(oid);
                    }
                }
                Some(CheckedBlob::Oversized) => {
                    loaded.insert(oid.to_string(), LoadedBlob::Oversized);
                }
                Some(CheckedBlob::Unreadable) | None => {
                    loaded.insert(oid.to_string(), LoadedBlob::Unreadable);
                }
            }
        }
    }

    if !to_fetch.is_empty() {
        let mut batch_input = Vec::with_capacity(to_fetch.len() * 41);
        for oid in &to_fetch {
            batch_input.extend_from_slice(oid.as_bytes());
            batch_input.push(b'\n');
        }
        let batch_out =
            git.run_in_repo_with_stdin(work_tree, ["cat-file", "--batch"], batch_input)?;
        parse_cat_file_batch(&batch_out, &mut loaded);
    }

    Ok((kept_count, loaded, budget_partial))
}

fn parse_cat_file_batch(bytes: &[u8], out: &mut HashMap<String, LoadedBlob>) {
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some(nl_rel) = bytes[pos..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let header_line = &bytes[pos..pos + nl_rel];
        let header_line = header_line.strip_suffix(b"\r").unwrap_or(header_line);
        pos += nl_rel + 1;

        let header = String::from_utf8_lossy(header_line);
        let mut parts = header.split_whitespace();
        let Some(oid) = parts.next() else { break };
        let Some(kind_or_missing) = parts.next() else {
            break;
        };
        if kind_or_missing == "missing" {
            out.insert(oid.to_string(), LoadedBlob::Unreadable);
            continue;
        }
        let Some(size) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
            break;
        };
        if pos + size > bytes.len() {
            out.insert(oid.to_string(), LoadedBlob::Unreadable);
            break;
        }
        let content = bytes[pos..pos + size].to_vec();
        pos += size;
        // Consume the trailing LF separating records.
        if pos < bytes.len() && bytes[pos] == b'\n' {
            pos += 1;
        }
        if kind_or_missing == "blob" {
            out.insert(oid.to_string(), LoadedBlob::Bytes(content));
        } else {
            out.insert(oid.to_string(), LoadedBlob::Unreadable);
        }
    }
}
