//! Isolated Git diff views and GitHub remote origin parsing.

use crate::WorkspaceError;
use crate::filter::is_builtin_secret;
use crate::git::{GitBinary, redact_git_text};
use crate::worktree::normalize_path;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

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

/// Summary of the uncommitted changes in `root`, one line per file. As isolated from the
/// repository's settings as [`git_view`].
pub fn diff_stat(git: &GitBinary, root: &Path) -> Result<String, WorkspaceError> {
    let git = git.with_work_tree(work_tree_of(root)?);
    let head = try_rev_parse_commit(&git, root, "HEAD")?;
    let mut args = vec![
        "diff",
        "--stat",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
        "--relative",
    ];
    args.extend(head.as_deref());
    let out = git.run_in_repo(root, args)?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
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
    let git = &git.with_work_tree(work_tree_of(root)?);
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
    let Ok(work_tree) = work_tree_of(root) else {
        return Ok(None);
    };
    let git = git.with_work_tree(work_tree);
    let Some(bytes) = git.run_in_repo_optional(root, ["config", "--get", "remote.origin.url"])?
    else {
        return Ok(None);
    };
    let url = String::from_utf8_lossy(&bytes);
    Ok(parse_github_origin(url.trim()))
}

/// The nearest folder at or above `root` that holds a repository, found without git.
///
/// The repository can name any other folder with `core.worktree`, also one on a server that
/// Windows would sign in to. Git must not look that up.
pub(crate) fn work_tree_of(root: &Path) -> Result<PathBuf, WorkspaceError> {
    root.ancestors()
        .find(|dir| {
            let marker = dir.join(".git");
            marker.is_file() || marker.join("HEAD").is_file()
        })
        .map(normalize_path)
        .ok_or_else(|| {
            WorkspaceError::Unsupported("the workspace is not in a git repository".to_string())
        })
}

/// Redacts private keys of which a diff shows only a part.
///
/// A hunk can start or end inside a key, so either marker or both can be missing. The key may
/// also be text in a program, with quotes and escapes around each line.
fn redact_key_parts(diff: &str) -> String {
    const MARK: &str = "[REDACTED]\n";
    let mut out = String::with_capacity(diff.len());
    // Where text that may belong to a key without a first line starts.
    let mut section = 0usize;
    let mut in_key = false;
    // Whether a key started in an earlier hunk of this file and its end was not shown. It may
    // have ended between the hunks, so only text that looks encoded is redacted.
    let mut unfinished = false;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            in_key = false;
            unfinished = false;
            out.push_str(line);
            section = out.len();
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            unfinished |= in_key;
            in_key = false;
            // Git repeats an earlier line of the file after the second `@@`.
            match rest.split_once(" @@ ") {
                Some((range, heading)) if is_base64(bare_text(heading), 16) => {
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
            unfinished = false;
            section = out.len();
        } else if in_key {
            // Already marked.
        } else if begins && !ends {
            in_key = true;
            out.push_str(MARK);
        } else if is_base64(
            bare_text(line.get(1..).unwrap_or_default()),
            if unfinished { 16 } else { 60 },
        ) {
            out.push_str(MARK);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// `line` without the quotes, escapes, and comment signs that can surround a line of a key.
fn bare_text(line: &str) -> &str {
    let mut text = line
        .trim()
        .trim_start_matches([' ', '\t', '"', '\'', '`', '#', '*', '/', '+', '(']);
    loop {
        let shorter = text.trim_end_matches([' ', '"', '\'', '`', '+', ',', ';', ')', '\\']);
        let shorter = shorter
            .strip_suffix("\\n")
            .or_else(|| shorter.strip_suffix("\\r"))
            .unwrap_or(shorter);
        if shorter.len() == text.len() {
            return text;
        }
        text = shorter;
    }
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

pub(crate) fn try_rev_parse_commit(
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

/// The default branch as `(full ref, commit)`, from local data only.
pub(crate) fn default_base(
    git: &GitBinary,
    root: &Path,
) -> Result<Option<(String, String)>, WorkspaceError> {
    if let Some(sym) =
        git.run_in_repo_optional(root, ["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])?
    {
        let target = String::from_utf8_lossy(&sym).trim().to_string();
        if target.starts_with("refs/remotes/")
            && let Some(oid) = try_rev_parse_commit(git, root, &target)?
        {
            return Ok(Some((target, oid)));
        }
    }
    for candidate in ["refs/heads/main", "refs/heads/master"] {
        if let Some(oid) = try_rev_parse_commit(git, root, candidate)? {
            return Ok(Some((candidate.to_string(), oid)));
        }
    }
    Ok(None)
}

fn resolve_branch_base(git: &GitBinary, root: &Path) -> Result<String, WorkspaceError> {
    if let Some((_, oid)) = default_base(git, root)? {
        return Ok(oid);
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
        let text = String::from_utf8_lossy(&chunk);
        if cut {
            out.push_str(without_last_lines(&text));
            return Ok(true);
        }
        out.push_str(&text);
    }

    Ok(out.len() >= collect_limit)
}

/// `text` without its last two lines. After a cut, the last one may be part of a secret, and
/// the one before may be the end of a key whose last line is missing.
fn without_last_lines(text: &str) -> &str {
    let mut ends = text.rmatch_indices('\n').map(|(at, _)| at + 1);
    let last = ends.next();
    ends.next().or(last).map_or("", |end| &text[..end])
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

/// Checks whether `root` is inside a Git work tree and returns its active branch
/// name (or short commit hash when detached). Runs through Zeal's isolated `git` runner.
#[must_use]
pub fn workspace_git_info(git: &GitBinary, root: &Path) -> (bool, Option<String>) {
    let Ok(Some(inside)) = git.run_in_repo_optional(root, ["rev-parse", "--is-inside-work-tree"])
    else {
        return (false, None);
    };
    if String::from_utf8_lossy(&inside).trim() != "true" {
        return (false, None);
    }
    if let Ok(Some(branch)) = git.run_in_repo_optional(root, ["symbolic-ref", "--short", "HEAD"]) {
        let name = String::from_utf8_lossy(&branch).trim().to_string();
        if !name.is_empty() {
            return (true, Some(name));
        }
    }
    if let Ok(Some(head)) = git.run_in_repo_optional(root, ["rev-parse", "--short", "HEAD"]) {
        let name = String::from_utf8_lossy(&head).trim().to_string();
        if !name.is_empty() {
            return (true, Some(name));
        }
    }
    (true, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_over_several_hunks_is_redacted() {
        let diff = "diff --git a/k b/k\n@@ -1,2 +1,3 @@\n+-----BEGIN PRIVATE KEY-----\n+KeyBodyOne1\n\
                    @@ -20,2 +21,2 @@\n KeyBodyShortLine123\n-old text\n+new text\n\
                    @@ -40 +41 @@\n KeyBodyLast1\n -----END PRIVATE KEY-----\n shown\n\
                    diff --git a/n b/n\n@@ -1 +1 @@\n+Abcdefghijk1234567\n";
        let out = redact_key_parts(diff);
        assert!(!out.contains("KeyBody"), "{out}");
        for text in ["+new text", " shown", "+Abcdefghijk1234567"] {
            assert!(out.contains(text), "{text}: {out}");
        }
    }

    #[test]
    fn a_key_in_program_text_is_redacted() {
        let body = format!("KeyBody1{}", "Ab3/".repeat(14));
        for line in [
            format!("+    \"{body}\\n\" +"),
            format!("-  '{body}',"),
            format!(" # {body}"),
            format!("+\"{body}\\r\\n\\"),
        ] {
            let out = redact_key_parts(&format!("@@ -9 +9 @@\n{line}\n+let x = 1;\n"));
            assert!(!out.contains("KeyBody"), "{out}");
            assert!(out.contains("let x = 1;"), "{out}");
        }
    }

    #[test]
    fn a_cut_drops_the_lines_that_may_be_incomplete() {
        assert_eq!(without_last_lines("a\nb\nKeyEnd\n---"), "a\nb\n");
        assert_eq!(without_last_lines("a\nsk-ant"), "a\n");
        assert_eq!(without_last_lines("sk-ant"), "");
    }
}
