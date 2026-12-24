//! Isolated Git diff views and GitHub remote origin parsing.

use crate::WorkspaceError;
use crate::filter::is_builtin_secret;
use crate::git::{GitBinary, redact_git_text};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;

const REDACTION_MARGIN_BYTES: usize = 64 * 1024;
const MAX_PATHS_PER_BATCH: usize = 100;
const MAX_BATCH_ARG_BYTES: usize = 16 * 1024;

/// Which diff to collect from a Git repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitView {
    /// Working tree compared against `HEAD`, plus untracked file names.
    WorkingTree,
    /// Staged index changes compared against `HEAD`.
    Staged,
    /// Current `HEAD` compared against the merge base with `origin/HEAD`, `main`, or `master`.
    Branch,
    /// Changes introduced by one commit (4 to 40 hex digits).
    Commit(String),
}

/// Computes a unified diff for `view` in `root` without any excluded paths,
/// redacted and bounded to `max_bytes`.
///
/// Runs through Zeal's isolated `git` runner and never invokes hooks, filters,
/// `diff.external`, `textconv`, or `core.fsmonitor` configured by the repository.
pub fn git_view(
    git: &GitBinary,
    root: &Path,
    view: &GitView,
    exclude: &dyn Fn(&str) -> bool,
    max_bytes: usize,
) -> Result<String, WorkspaceError> {
    check_work_tree(git, root)?;
    let collect_limit = max_bytes.saturating_add(REDACTION_MARGIN_BYTES);
    let mut raw = String::new();
    let mut truncated_early = false;

    match view {
        GitView::WorkingTree => {
            if let Some(head) = try_rev_parse_commit(git, root, "HEAD")? {
                let name_out = git.run_in_repo(
                    root,
                    [
                        "diff",
                        "--name-only",
                        "-z",
                        "--relative",
                        "--no-renames",
                        "--ignore-submodules=all",
                        head.as_str(),
                    ],
                )?;
                let paths = parse_filtered_paths(&name_out, exclude);
                let base_args = [
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--ignore-submodules=all",
                    "--relative",
                    head.as_str(),
                ];
                truncated_early |=
                    collect_diff_batches(git, root, &base_args, &paths, collect_limit, &mut raw)?;
            } else {
                let name_out = git.run_in_repo(
                    root,
                    [
                        "diff",
                        "--cached",
                        "--name-only",
                        "-z",
                        "--relative",
                        "--no-renames",
                        "--ignore-submodules=all",
                    ],
                )?;
                let paths = parse_filtered_paths(&name_out, exclude);
                let base_args = [
                    "diff",
                    "--cached",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--ignore-submodules=all",
                    "--relative",
                ];
                truncated_early |=
                    collect_diff_batches(git, root, &base_args, &paths, collect_limit, &mut raw)?;
            }

            if raw.len() < collect_limit {
                let untracked_out =
                    git.run_in_repo(root, ["ls-files", "--others", "--exclude-standard", "-z"])?;
                let untracked = parse_filtered_paths(&untracked_out, exclude);
                if !untracked.is_empty() {
                    if !raw.is_empty() && !raw.ends_with('\n') {
                        raw.push('\n');
                    }
                    if !raw.is_empty() {
                        raw.push('\n');
                    }
                    raw.push_str("Untracked files:\n");
                    for path in untracked {
                        raw.push_str(&path);
                        raw.push('\n');
                        if raw.len() >= collect_limit {
                            truncated_early = true;
                            break;
                        }
                    }
                }
            }
        }
        GitView::Staged => {
            let name_out = git.run_in_repo(
                root,
                [
                    "diff",
                    "--cached",
                    "--name-only",
                    "-z",
                    "--relative",
                    "--no-renames",
                    "--ignore-submodules=all",
                ],
            )?;
            let paths = parse_filtered_paths(&name_out, exclude);
            let base_args = [
                "diff",
                "--cached",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=all",
                "--relative",
            ];
            truncated_early |=
                collect_diff_batches(git, root, &base_args, &paths, collect_limit, &mut raw)?;
        }
        GitView::Branch => {
            let base_oid = resolve_branch_base(git, root)?;
            let mb_out = git.run_in_repo(root, ["merge-base", base_oid.as_str(), "HEAD"])?;
            let merge_base = String::from_utf8_lossy(&mb_out).trim().to_string();
            let name_out = git.run_in_repo(
                root,
                [
                    "diff",
                    "--name-only",
                    "-z",
                    "--relative",
                    "--no-renames",
                    "--ignore-submodules=all",
                    merge_base.as_str(),
                    "HEAD",
                ],
            )?;
            let paths = parse_filtered_paths(&name_out, exclude);
            let base_args = [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=all",
                "--relative",
                merge_base.as_str(),
                "HEAD",
            ];
            truncated_early |=
                collect_diff_batches(git, root, &base_args, &paths, collect_limit, &mut raw)?;
        }
        GitView::Commit(sha) => {
            if !is_valid_commit_sha(sha) {
                return Err(WorkspaceError::Unsupported(format!(
                    "invalid commit hash '{sha}': expected 4 to 40 hex digits"
                )));
            }
            let commit_oid =
                try_rev_parse_commit(git, root, sha)?.ok_or_else(|| WorkspaceError::Git {
                    command: "rev-parse".to_string(),
                    detail: format!("commit '{sha}' not found"),
                })?;
            let parent_spec = format!("{commit_oid}^1");
            if let Some(parent_oid) = try_rev_parse_commit(git, root, &parent_spec)? {
                let name_out = git.run_in_repo(
                    root,
                    [
                        "diff",
                        "--name-only",
                        "-z",
                        "--relative",
                        "--no-renames",
                        "--ignore-submodules=all",
                        parent_oid.as_str(),
                        commit_oid.as_str(),
                    ],
                )?;
                let paths = parse_filtered_paths(&name_out, exclude);
                let base_args = [
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--ignore-submodules=all",
                    "--relative",
                    parent_oid.as_str(),
                    commit_oid.as_str(),
                ];
                truncated_early |=
                    collect_diff_batches(git, root, &base_args, &paths, collect_limit, &mut raw)?;
            } else {
                // Root (first) commit has no parent; use diff-tree --root.
                let name_out = git.run_in_repo(
                    root,
                    [
                        "diff-tree",
                        "--root",
                        "--no-commit-id",
                        "-r",
                        "--name-only",
                        "-z",
                        "--relative",
                        "--no-renames",
                        "--ignore-submodules=all",
                        commit_oid.as_str(),
                    ],
                )?;
                let paths = parse_filtered_paths(&name_out, exclude);
                let base_args = [
                    "diff-tree",
                    "--root",
                    "--no-commit-id",
                    "-r",
                    "-p",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--ignore-submodules=all",
                    "--relative",
                    commit_oid.as_str(),
                ];
                truncated_early |=
                    collect_diff_batches(git, root, &base_args, &paths, collect_limit, &mut raw)?;
            }
        }
    }

    let redacted = redact_git_text(&redact_key_parts(&raw));
    if redacted.len() <= max_bytes && !truncated_early {
        return Ok(redacted);
    }

    let mut end = max_bytes.min(redacted.len());
    while end > 0 && !redacted.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &redacted[..end];
    if slice.is_empty() {
        Ok(format!("[truncated: diff exceeded {max_bytes} bytes]"))
    } else {
        Ok(format!(
            "{slice}\n[truncated: diff exceeded {max_bytes} bytes]"
        ))
    }
}

/// Returns `(owner, repo)` if the repository's `origin` remote points to `github.com`.
///
/// Never returns or includes the raw remote URL, which may embed credentials.
pub fn github_origin(
    git: &GitBinary,
    root: &Path,
) -> Result<Option<(String, String)>, WorkspaceError> {
    let Some(bytes) = git.run_in_repo_optional(root, ["config", "--get", "remote.origin.url"])?
    else {
        return Ok(None);
    };
    let url = String::from_utf8_lossy(&bytes);
    Ok(parse_github_origin(url.trim()))
}

/// Fails unless git works on files at or around `root`. The repository can name any other
/// folder with `core.worktree`.
fn check_work_tree(git: &GitBinary, root: &Path) -> Result<(), WorkspaceError> {
    let fail = |detail: &str| WorkspaceError::Git {
        command: "rev-parse".to_string(),
        detail: detail.to_string(),
    };
    let out = git
        .run_in_repo_optional(root, ["rev-parse", "--show-toplevel"])?
        .ok_or_else(|| fail("the workspace is not a git work tree"))?;
    let text = String::from_utf8_lossy(&out);
    let top = Path::new(text.trim_end_matches(['\r', '\n']));
    let top = std::fs::canonicalize(top).map_err(|err| WorkspaceError::io(top, err))?;
    let root = std::fs::canonicalize(root).map_err(|err| WorkspaceError::io(root, err))?;
    if root.starts_with(&top) {
        Ok(())
    } else {
        Err(fail("the repository's work tree is outside the workspace"))
    }
}

/// Redacts private keys of which a diff shows only a part.
///
/// A hunk can start or end inside a key, so either marker or both can be missing.
fn redact_key_parts(diff: &str) -> String {
    const MARK: &str = "[REDACTED]\n";
    let mut out = String::with_capacity(diff.len());
    // Where text that may belong to a key without a first line starts.
    let mut section = 0usize;
    let mut in_key = false;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            in_key = false;
            out.push_str(line);
            section = out.len();
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            in_key = false;
            // Git repeats an earlier line of the file after the second `@@`.
            match rest.split_once(" @@ ") {
                Some((range, heading)) if is_base64(heading.trim(), 16) => {
                    out.push_str(&format!("@@ {range} @@\n"));
                }
                _ => out.push_str(line),
            }
            section = out.len();
            continue;
        }
        let begins = line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----");
        let ends = line.contains("-----END ") && line.contains("PRIVATE KEY-----");
        if ends && !begins {
            if !in_key {
                out.truncate(section);
                out.push_str(MARK);
            }
            in_key = false;
            section = out.len();
        } else if in_key {
            // Already marked.
        } else if begins && !ends {
            in_key = true;
            out.push_str(MARK);
        } else if is_base64(line.get(1..).unwrap_or_default().trim(), 60) {
            out.push_str(MARK);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Whether `text` is one word of at least `min_len` characters that looks like encoded data.
fn is_base64(text: &str, min_len: usize) -> bool {
    text.len() >= min_len
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        && text.bytes().any(|b| b.is_ascii_digit())
        && text.bytes().any(|b| b.is_ascii_uppercase())
        && text.bytes().any(|b| b.is_ascii_lowercase())
}

fn is_valid_commit_sha(sha: &str) -> bool {
    (4..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn try_rev_parse_commit(
    git: &GitBinary,
    root: &Path,
    rev: &str,
) -> Result<Option<String>, WorkspaceError> {
    let spec = format!("{rev}^{{commit}}");
    let Some(out) = git.run_in_repo_optional(root, ["rev-parse", "--verify", "-q", &spec])? else {
        return Ok(None);
    };
    let oid = String::from_utf8_lossy(&out).trim().to_string();
    if oid.is_empty() {
        Ok(None)
    } else {
        Ok(Some(oid))
    }
}

fn resolve_branch_base(git: &GitBinary, root: &Path) -> Result<String, WorkspaceError> {
    if let Some(sym) =
        git.run_in_repo_optional(root, ["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])?
    {
        let target = String::from_utf8_lossy(&sym).trim().to_string();
        if !target.is_empty()
            && let Some(oid) = try_rev_parse_commit(git, root, &target)?
        {
            return Ok(oid);
        }
    }
    for candidate in [
        "refs/remotes/origin/HEAD",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        if let Some(oid) = try_rev_parse_commit(git, root, candidate)? {
            return Ok(oid);
        }
    }
    Err(WorkspaceError::Git {
        command: "merge-base".to_string(),
        detail: "could not find base branch (origin/HEAD, main, or master)".to_string(),
    })
}

fn parse_filtered_paths(bytes: &[u8], exclude: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut paths = Vec::new();
    // Git also matches everything below a path. When a file was replaced by a folder of the
    // same name, asking for the file would show the excluded files in that folder.
    let mut parents_of_excluded = HashSet::new();
    for entry in bytes.split(|b| *b == 0) {
        let rel = String::from_utf8_lossy(entry).replace('\\', "/");
        if rel.is_empty() || rel.ends_with('/') {
            continue;
        }
        if is_builtin_secret(&rel) || exclude(&rel) {
            for (end, _) in rel.match_indices('/') {
                parents_of_excluded.insert(rel[..end].to_string());
            }
            continue;
        }
        paths.push(rel);
    }
    paths.retain(|path| !parents_of_excluded.contains(path));
    paths
}

fn collect_diff_batches(
    git: &GitBinary,
    root: &Path,
    base_args: &[&str],
    paths: &[String],
    collect_limit: usize,
    out: &mut String,
) -> Result<bool, WorkspaceError> {
    if paths.is_empty() {
        return Ok(false);
    }

    let mut idx = 0usize;
    while idx < paths.len() {
        if out.len() >= collect_limit {
            return Ok(true);
        }
        let mut args: Vec<OsString> = base_args.iter().map(OsString::from).collect();
        // The settings could add colour codes, which would hide secrets from redaction, or
        // leave out the lines around a change, which show where a private key ends.
        args.splice(1..1, ["--no-color", "--unified=3"].map(OsString::from));
        args.push(OsString::from("--"));

        let mut batch_count = 0usize;
        let mut batch_bytes = 0usize;
        while idx < paths.len() {
            let p = &paths[idx];
            if batch_count > 0
                && (batch_count >= MAX_PATHS_PER_BATCH
                    || batch_bytes.saturating_add(p.len()) > MAX_BATCH_ARG_BYTES)
            {
                break;
            }
            args.push(OsString::from(p));
            batch_count += 1;
            batch_bytes = batch_bytes.saturating_add(p.len());
            idx += 1;
        }

        let room = collect_limit.saturating_sub(out.len());
        let (chunk, cut) = git.run_in_repo_limited(root, &args, room)?;
        out.push_str(&String::from_utf8_lossy(&chunk));
        if cut {
            return Ok(true);
        }
    }

    Ok(out.len() >= collect_limit)
}

fn parse_github_origin(url: &str) -> Option<(String, String)> {
    if url.is_empty() {
        return None;
    }

    let path_part = if let Some(rest) = strip_scheme(url) {
        // `<authority>/<path>`
        let (authority, path) = rest.split_once('/')?;
        // Strip optional `user[:pass]@`.
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        // Strip optional `:port`.
        let host = host_port.split_once(':').map_or(host_port, |(h, _)| h);
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        path
    } else if let Some((left, path)) = url.split_once(':') {
        // SCP-like: `[user@]github.com:owner/repo.git`
        if left.contains('/') {
            return None;
        }
        let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        path
    } else {
        return None;
    };

    if path_part.contains('?') || path_part.contains('#') {
        return None;
    }
    let trimmed = path_part.trim_start_matches('/').trim_end_matches('/');
    let stripped = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let mut parts = stripped.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if is_valid_github_ident(owner) && is_valid_github_ident(repo) {
        Some((owner.to_string(), repo.to_string()))
    } else {
        None
    }
}

fn strip_scheme(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.eq_ignore_ascii_case("https")
        || scheme.eq_ignore_ascii_case("http")
        || scheme.eq_ignore_ascii_case("ssh")
        || scheme.eq_ignore_ascii_case("git")
    {
        Some(rest)
    } else {
        None
    }
}

fn is_valid_github_ident(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
