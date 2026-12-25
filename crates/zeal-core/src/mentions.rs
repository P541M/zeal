//! Local and plugin mention attachment resolution for Zeal.

use crate::code_intel::{SymbolIndexes, is_excluded};
use crate::context::{Trust, frame};
use crate::extensions::Extensions;
use crate::permissions::redact_secrets;
use crate::pins::{has_windows_ads, read_bounded_file, resolve_and_validate_path};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zeal_plugins::mention::{Found, Mention};
use zeal_protocol::{AttachedItem, MentionSuggestion, MentionSuggestionKind};
use zeal_tools::symbols::SymbolSearchArgs;
use zeal_tools::{AstOutlineArgs, ListFilesArgs, ast_outline, list_files};
use zeal_workspace::{GitBinary, GitView, git_view, is_builtin_secret};

const MAX_FILE_BYTES: usize = 24_000;
const MAX_DIR_FILES: usize = 200;
const MAX_DIR_CHARS: usize = 8_000;
const MAX_SYMBOL_DEFS: usize = 5;
const MAX_SYMBOL_LINES: u32 = 200;
const DIR_OUTLINE_MARGIN_BYTES: usize = 64 * 1024;
const MAX_SUGGEST_FILES: usize = 10_000;

/// Returns ranked `@` mention autocomplete suggestions for `query` inside
/// `workspace_root`, strictly filtering out protected secret and control paths.
pub(crate) async fn suggest_mentions(
    workspace_root: &Path,
    query: &str,
    limit: u32,
    symbols: &SymbolIndexes,
    extensions: Option<&Extensions>,
    extra_protected_globs: &[String],
) -> Vec<MentionSuggestion> {
    let eff_limit = if limit == 0 {
        20usize
    } else {
        limit.min(50) as usize
    };
    let needle = query
        .trim()
        .trim_start_matches('@')
        .replace('\\', "/")
        .to_ascii_lowercase();
    let mut candidates: Vec<(u8, u8, MentionSuggestion)> = Vec::new();

    // 0. Built-in syntax hint (`@symbol:` prefix discovery).
    {
        let (label, detail) = ("@symbol:", "Reference a code symbol by name");
        let key = label.trim_start_matches('@');
        if let Some(tier) =
            match_tier(key, &needle).or_else(|| needle.starts_with("symbol:").then_some(0))
        {
            candidates.push((
                tier,
                0,
                MentionSuggestion {
                    kind: MentionSuggestionKind::Builtin,
                    label: label.to_string(),
                    detail: detail.to_string(),
                    insert_text: label.to_string(),
                },
            ));
        }
    }

    // 1. Built-in Git diff mentions.
    for (label, detail) in [
        ("@git-diff", "Working tree diff"),
        ("@git-staged", "Staged changes diff"),
        ("@git-branch", "Branch diff vs base"),
    ] {
        let key = label.trim_start_matches('@');
        if let Some(tier) = match_tier(key, &needle).or_else(|| {
            (!needle.is_empty())
                .then_some(detail)
                .and_then(|d| d.to_ascii_lowercase().contains(&needle).then_some(2))
        }) {
            candidates.push((
                tier,
                0,
                MentionSuggestion {
                    kind: MentionSuggestionKind::Git,
                    label: label.to_string(),
                    detail: detail.to_string(),
                    insert_text: label.to_string(),
                },
            ));
        }
    }

    // 2. Enabled plugin mentions.
    if let Some(ext) = extensions {
        for (id, name, mentions) in ext.enabled_plugin_mentions() {
            let prefix = format!("@{id}:");
            if let Some(tier) = match_tier(&id, &needle)
                .or_else(|| name.to_ascii_lowercase().contains(&needle).then_some(2))
            {
                let detail = if mentions.is_empty() {
                    name.clone()
                } else {
                    format!("{name} ({})", mentions.join(", "))
                };
                candidates.push((
                    tier,
                    1,
                    MentionSuggestion {
                        kind: MentionSuggestionKind::Plugin,
                        label: prefix.clone(),
                        detail,
                        insert_text: prefix,
                    },
                ));
            }
            for mention in mentions {
                let key = mention.trim_start_matches('@');
                if let Some(tier) = match_tier(key, &needle) {
                    candidates.push((
                        tier,
                        1,
                        MentionSuggestion {
                            kind: MentionSuggestionKind::Plugin,
                            label: mention.clone(),
                            detail: name.clone(),
                            insert_text: mention,
                        },
                    ));
                }
            }
        }
    }

    // 3. Workspace files and folders (excluding all protected/secret paths).
    let root = workspace_root.to_path_buf();
    let globs = extra_protected_globs.to_vec();
    let file_items = tokio::task::spawn_blocking(move || {
        let raw_files = list_files(
            &root,
            &ListFilesArgs {
                path: None,
                max_results: Some(MAX_SUGGEST_FILES),
            },
        )
        .unwrap_or_default();
        let mut safe_files = Vec::new();
        let mut folders = BTreeSet::new();
        for path in raw_files {
            let norm = path.replace('\\', "/");
            let trimmed = norm.trim_start_matches("./");
            if trimmed.is_empty() || is_protected_suggestion(trimmed, &globs) {
                continue;
            }
            safe_files.push(trimmed.to_string());
            let mut cur = trimmed;
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if !parent.is_empty() && !is_protected_suggestion(parent, &globs) {
                    folders.insert(format!("{parent}/"));
                }
                cur = parent;
            }
        }
        safe_files.sort();
        (safe_files, folders)
    })
    .await
    .unwrap_or_default();

    for file in file_items.0 {
        if let Some(tier) = match_path_tier(&file, &needle) {
            let insert_text = format_path_mention(&file);
            candidates.push((
                tier,
                2,
                MentionSuggestion {
                    kind: MentionSuggestionKind::File,
                    label: file,
                    detail: "file".to_string(),
                    insert_text,
                },
            ));
        }
    }
    for folder in file_items.1 {
        if let Some(tier) = match_path_tier(&folder, &needle) {
            let insert_text = format_path_mention(&folder);
            candidates.push((
                tier,
                3,
                MentionSuggestion {
                    kind: MentionSuggestionKind::Folder,
                    label: folder,
                    detail: "folder".to_string(),
                    insert_text,
                },
            ));
        }
    }

    // 4. Symbols via code intelligence index.
    let sym_query = needle
        .strip_prefix("symbol:")
        .unwrap_or(needle.as_str())
        .trim();
    if sym_query.len() >= 2 {
        if let Ok(found) = symbols
            .search(
                workspace_root,
                extra_protected_globs,
                SymbolSearchArgs {
                    query: sym_query.to_string(),
                    kind: None,
                    path: None,
                    max_results: Some(eff_limit),
                },
            )
            .await
        {
            for sym in found.symbols {
                let norm = sym.path.replace('\\', "/");
                if is_protected_suggestion(&norm, extra_protected_globs) {
                    continue;
                }
                let tier = match_tier(&sym.name, sym_query).unwrap_or(2);
                candidates.push((
                    tier,
                    4,
                    MentionSuggestion {
                        kind: MentionSuggestionKind::Symbol,
                        label: sym.name.clone(),
                        detail: format!("{norm}:{}", sym.line),
                        insert_text: format!("@symbol:{}", sym.name),
                    },
                ));
            }
        }
    }

    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.label.cmp(&b.2.label))
    });

    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for (_, _, item) in candidates {
        if seen.insert(item.insert_text.clone()) {
            items.push(item);
            if items.len() >= eff_limit {
                break;
            }
        }
    }
    items
}

fn is_protected_suggestion(rel: &str, globs: &[String]) -> bool {
    is_excluded(rel, globs) || is_builtin_secret(rel)
}

fn format_path_mention(rel: &str) -> String {
    if rel.chars().any(char::is_whitespace) {
        format!("@\"{rel}\"")
    } else {
        format!("@{rel}")
    }
}

fn match_tier(candidate: &str, needle: &str) -> Option<u8> {
    if needle.is_empty() {
        return Some(1);
    }
    let lower = candidate.to_ascii_lowercase();
    if lower == needle {
        Some(0)
    } else if lower.starts_with(needle) {
        Some(1)
    } else if lower.contains(needle) {
        Some(2)
    } else {
        None
    }
}

fn match_path_tier(path: &str, needle: &str) -> Option<u8> {
    if needle.is_empty() {
        return Some(1);
    }
    let lower = path.to_ascii_lowercase();
    let file_name = lower
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(&lower);
    if file_name == needle || lower == needle {
        Some(0)
    } else if file_name.starts_with(needle) || lower.starts_with(needle) {
        Some(1)
    } else if lower.contains(needle) {
        Some(2)
    } else {
        None
    }
}

/// Resolved attachment ready to report in `ContextAttached` and include in a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub item: AttachedItem,
    /// Framed `<zeal-context kind="mention" trust="data">` block, or `None` on error.
    pub block: Option<String>,
}

/// Workspace state used to resolve local `@` mentions.
pub struct LocalContext {
    root: PathBuf,
    globs: Vec<String>,
    git: Option<GitBinary>,
    symbols: Arc<SymbolIndexes>,
}

impl LocalContext {
    /// Creates a new [`LocalContext`] with its own symbol index (suitable for tests).
    #[must_use]
    pub fn new(root: PathBuf, globs: Vec<String>, git: Option<GitBinary>) -> Self {
        Self {
            root,
            globs,
            git,
            symbols: Arc::new(SymbolIndexes::default()),
        }
    }

    /// Reuses a shared [`SymbolIndexes`] cache (used by `CoreEngine`).
    #[must_use]
    pub(crate) fn with_symbols(mut self, symbols: Arc<SymbolIndexes>) -> Self {
        self.symbols = symbols;
        self
    }
}

/// Resolves one local mention into a framed attachment.
///
/// Returns `None` when `found` looks like ordinary text (an unquoted single
/// word without `/`, `\`, or `.` that does not exist in the workspace), for
/// plugin mentions, or when `cancel` is already triggered.
pub async fn attach_local(
    ctx: &LocalContext,
    found: &Found,
    remaining_bytes: usize,
    cancel: &CancellationToken,
) -> Option<Attachment> {
    if cancel.is_cancelled() {
        return None;
    }

    match &found.mention {
        Mention::Plugin { .. } => None,
        Mention::Path {
            path,
            lines,
            quoted,
        } => {
            attach_path(
                ctx,
                &found.label,
                path,
                *lines,
                *quoted,
                remaining_bytes,
                cancel,
            )
            .await
        }
        Mention::Symbol(name) => {
            Some(attach_symbol(ctx, &found.label, name, remaining_bytes, cancel).await)
        }
        Mention::GitDiff => Some(
            attach_git(
                ctx,
                &found.label,
                GitView::WorkingTree,
                "working tree",
                remaining_bytes,
                cancel,
            )
            .await,
        ),
        Mention::GitStaged => Some(
            attach_git(
                ctx,
                &found.label,
                GitView::Staged,
                "staged",
                remaining_bytes,
                cancel,
            )
            .await,
        ),
        Mention::GitBranch => Some(
            attach_git(
                ctx,
                &found.label,
                GitView::Branch,
                "branch",
                remaining_bytes,
                cancel,
            )
            .await,
        ),
        Mention::Commit(sha) => Some(
            attach_git(
                ctx,
                &found.label,
                GitView::Commit(sha.clone()),
                &format!("commit {sha}"),
                remaining_bytes,
                cancel,
            )
            .await,
        ),
    }
}

/// Wraps text from an external source (such as a plugin) as a framed mention block.
#[must_use]
pub fn attach_text(label: &str, text: &str, remaining_bytes: usize) -> Attachment {
    if remaining_bytes == 0 {
        return error_attachment(label, "mention byte budget exceeded");
    }

    let redacted = redact_secrets(text);
    let truncated = redacted.len() > remaining_bytes;
    let (fitted, used) = fit_bytes(&redacted, remaining_bytes, "mention limit");
    let body = format!("{label}\n\n{fitted}");
    ok_attachment(label, body, used, truncated)
}

async fn attach_path(
    ctx: &LocalContext,
    label: &str,
    raw_path: &str,
    lines: Option<(u32, u32)>,
    quoted: bool,
    remaining_bytes: usize,
    cancel: &CancellationToken,
) -> Option<Attachment> {
    let root = ctx.root.clone();
    let globs = ctx.globs.clone();
    let label_owned = label.to_string();
    let raw_owned = raw_path.to_string();

    let task = tokio::task::spawn_blocking(move || {
        let trimmed = raw_owned.trim();

        // An unquoted bare word without `/`, `\`, or `.` that does not exist
        // in the workspace is ordinary text (e.g. `@param`), not a mention.
        if !quoted
            && lines.is_none()
            && !trimmed.is_empty()
            && !trimmed.contains(['/', '\\', '.'])
            && !has_windows_ads(trimmed)
        {
            let candidate = root.join(trimmed);
            if std::fs::symlink_metadata(&candidate).is_err() {
                return None;
            }
        }

        if remaining_bytes == 0 {
            return Some(error_attachment(
                &label_owned,
                "mention byte budget exceeded",
            ));
        }

        let explicit_dir = trimmed.ends_with('/') || trimmed.ends_with('\\');
        let lookup = if explicit_dir {
            let stripped = trimmed.trim_end_matches(['/', '\\']);
            if stripped.is_empty() { "." } else { stripped }
        } else {
            trimmed
        };

        let (rel, canonical) = match resolve_and_validate_path(&root, lookup, &globs) {
            Ok(pair) => pair,
            Err(reason) => return Some(error_attachment(&label_owned, reason)),
        };

        let is_dir = match std::fs::metadata(&canonical) {
            Ok(meta) => meta.is_dir(),
            Err(err) => {
                return Some(error_attachment(
                    &label_owned,
                    format!("cannot access '{lookup}': {err}"),
                ));
            }
        };

        if explicit_dir || is_dir {
            if !is_dir {
                return Some(error_attachment(
                    &label_owned,
                    format!("'{lookup}' is not a directory"),
                ));
            }
            if lines.is_some() {
                return Some(error_attachment(
                    &label_owned,
                    "cannot specify a line range for a directory",
                ));
            }
            return Some(read_directory_mention(
                &root,
                &rel,
                &globs,
                &label_owned,
                remaining_bytes,
            ));
        }

        let limit_name = if remaining_bytes < MAX_FILE_BYTES {
            "mention limit"
        } else {
            "file limit"
        };
        match read_bounded_file(
            &root,
            &raw_owned,
            &globs,
            lines,
            MAX_FILE_BYTES,
            remaining_bytes,
            limit_name,
        ) {
            Ok(read) => {
                let header = match lines {
                    Some((start, end)) => format!("Path: {} (lines {start}-{end})", read.rel),
                    None => format!("Path: {}", read.rel),
                };
                let body = format!("{header}\n\n{}", read.body);
                Some(ok_attachment(
                    &label_owned,
                    body,
                    read.bytes,
                    read.truncated,
                ))
            }
            Err(reason) => Some(error_attachment(&label_owned, reason)),
        }
    });

    tokio::select! {
        _ = cancel.cancelled() => None,
        res = task => match res {
            Ok(att) => att,
            Err(err) => Some(error_attachment(label, format!("attachment task failed: {err}"))),
        },
    }
}

fn read_directory_mention(
    root: &Path,
    rel: &str,
    globs: &[String],
    label: &str,
    remaining_bytes: usize,
) -> Attachment {
    let list_args = ListFilesArgs {
        path: (!rel.is_empty()).then(|| rel.to_string()),
        max_results: Some(MAX_DIR_FILES),
    };
    let files = match list_files(root, &list_args) {
        Ok(paths) => paths
            .into_iter()
            .filter(|p| !is_excluded(p, globs))
            .collect::<Vec<_>>(),
        Err(err) => return error_attachment(label, format!("cannot list directory: {err}")),
    };

    let mut raw = String::new();
    raw.push_str("Files:\n");
    if files.is_empty() {
        raw.push_str("(none)\n");
    } else {
        for f in &files {
            raw.push_str(f);
            raw.push('\n');
        }
    }

    let collect_cap = remaining_bytes
        .min(MAX_DIR_CHARS.saturating_mul(4))
        .saturating_add(DIR_OUTLINE_MARGIN_BYTES);
    let mut symbol_section = String::new();
    for f in &files {
        if raw.len().saturating_add(symbol_section.len()) >= collect_cap {
            break;
        }
        if let Ok(syms) = ast_outline(root, &AstOutlineArgs { path: f.clone() }, &|p| {
            is_excluded(p, globs)
        }) && !syms.is_empty()
        {
            symbol_section.push_str(f);
            symbol_section.push_str(":\n");
            for sym in syms {
                symbol_section.push_str(&format!("  {} {}\n", sym.line, sym.signature));
                if raw.len().saturating_add(symbol_section.len()) >= collect_cap {
                    break;
                }
            }
        }
    }

    if !symbol_section.is_empty() {
        raw.push_str("\nSymbols:\n");
        raw.push_str(&symbol_section);
    }

    let redacted = redact_secrets(raw.trim_end());
    let (char_bounded, cut_by_chars) = fit_chars(&redacted, MAX_DIR_CHARS);
    let cut_by_bytes = char_bounded.len() > remaining_bytes;
    let (fitted, used) = if cut_by_bytes {
        fit_bytes(char_bounded, remaining_bytes, "mention limit")
    } else if cut_by_chars {
        (
            format!("{char_bounded}\n[truncated: exceeded directory limit]"),
            char_bounded.len(),
        )
    } else {
        (char_bounded.to_string(), char_bounded.len())
    };

    let display_dir = if rel.is_empty() {
        ".".to_string()
    } else {
        format!("{rel}/")
    };
    let body = format!("Path: {display_dir}\n\n{fitted}");
    ok_attachment(label, body, used, cut_by_chars || cut_by_bytes)
}

async fn attach_symbol(
    ctx: &LocalContext,
    label: &str,
    name: &str,
    remaining_bytes: usize,
    cancel: &CancellationToken,
) -> Attachment {
    if remaining_bytes == 0 {
        return error_attachment(label, "mention byte budget exceeded");
    }

    let found = tokio::select! {
        _ = cancel.cancelled() => return error_attachment(label, "cancelled"),
        res = ctx.symbols.exact_symbols(&ctx.root, &ctx.globs, name, MAX_SYMBOL_DEFS) => match res {
            Ok(syms) => syms,
            Err(err) => return error_attachment(label, format!("symbol search failed: {err}")),
        },
    };

    if found.is_empty() {
        return error_attachment(label, format!("symbol '{name}' not found"));
    }

    let root = ctx.root.clone();
    let globs = ctx.globs.clone();
    let name_owned = name.to_string();
    let label_owned = label.to_string();

    let task = tokio::task::spawn_blocking(move || {
        let mut budget = MAX_FILE_BYTES.min(remaining_bytes);
        let mut sections = Vec::new();
        let mut total_bytes = 0usize;
        let mut any_truncated = false;

        for sym in found {
            if budget == 0 {
                any_truncated = true;
                break;
            }
            let max_end = sym.line.saturating_add(MAX_SYMBOL_LINES - 1);
            let sym_end = sym.end_line.max(sym.line);
            let (end_line, cut_lines) = if sym_end > max_end {
                (max_end, true)
            } else {
                (sym_end, false)
            };

            let read = match read_bounded_file(
                &root,
                &sym.path,
                &globs,
                Some((sym.line, end_line)),
                budget,
                budget,
                "symbol limit",
            ) {
                Ok(r) => r,
                Err(_) => continue,
            };

            let mut snippet = read.body;
            if cut_lines {
                snippet.push_str("\n[truncated: definition exceeded 200 lines]");
                any_truncated = true;
            }
            if read.truncated {
                any_truncated = true;
            }
            total_bytes = total_bytes.saturating_add(read.bytes);
            budget = budget.saturating_sub(read.bytes);
            sections.push(format!(
                "File: {} (lines {}-{end_line})\n{snippet}",
                read.rel, sym.line
            ));
        }

        if sections.is_empty() {
            return error_attachment(
                &label_owned,
                format!("could not read definitions for symbol '{name_owned}'"),
            );
        }

        let body = format!("Symbol: {name_owned}\n\n{}", sections.join("\n\n"));
        ok_attachment(&label_owned, body, total_bytes, any_truncated)
    });

    tokio::select! {
        _ = cancel.cancelled() => error_attachment(label, "cancelled"),
        res = task => match res {
            Ok(att) => att,
            Err(err) => error_attachment(label, format!("symbol task failed: {err}")),
        },
    }
}

async fn attach_git(
    ctx: &LocalContext,
    label: &str,
    view: GitView,
    desc: &str,
    remaining_bytes: usize,
    cancel: &CancellationToken,
) -> Attachment {
    if remaining_bytes == 0 {
        return error_attachment(label, "mention byte budget exceeded");
    }
    let Some(git) = ctx.git.clone() else {
        return error_attachment(label, "git is not available");
    };

    let root = ctx.root.clone();
    let globs = ctx.globs.clone();
    let label_owned = label.to_string();
    let desc_owned = desc.to_string();
    let cap = MAX_FILE_BYTES.min(remaining_bytes);
    let fetch_cap = cap.saturating_add(DIR_OUTLINE_MARGIN_BYTES);

    let task = tokio::task::spawn_blocking(move || {
        match git_view(
            &git,
            &root,
            &view,
            &|rel| is_excluded(rel, &globs),
            fetch_cap,
        ) {
            Ok(diff) => {
                let redacted = redact_secrets(&diff);
                let already_cut = redacted.contains("[truncated: diff exceeded");
                let truncated = already_cut || redacted.len() > cap;
                let (fitted, used) = if redacted.is_empty() {
                    ("(no changes)".to_string(), 0)
                } else {
                    fit_bytes(&redacted, cap, "diff limit")
                };
                let body = format!("Diff: {desc_owned}\n\n{fitted}");
                ok_attachment(&label_owned, body, used, truncated)
            }
            Err(err) => error_attachment(&label_owned, err.to_string()),
        }
    });

    tokio::select! {
        _ = cancel.cancelled() => error_attachment(label, "cancelled"),
        res = task => match res {
            Ok(att) => att,
            Err(err) => error_attachment(label, format!("git diff task failed: {err}")),
        },
    }
}

fn ok_attachment(label: &str, body: String, bytes: usize, truncated: bool) -> Attachment {
    Attachment {
        item: AttachedItem {
            label: label.to_string(),
            bytes: bytes as u64,
            truncated,
            error: None,
        },
        block: Some(frame("mention", Trust::Data, &body)),
    }
}

/// An item that could not be attached, with the reason.
pub(crate) fn error_attachment(label: &str, reason: impl AsRef<str>) -> Attachment {
    Attachment {
        item: AttachedItem {
            label: label.to_string(),
            bytes: 0,
            truncated: false,
            error: Some(redact_secrets(reason.as_ref())),
        },
        block: None,
    }
}

fn fit_bytes(text: &str, max_bytes: usize, limit_name: &str) -> (String, usize) {
    if text.len() <= max_bytes {
        return (text.to_string(), text.len());
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &text[..end];
    (
        format!("{slice}\n[truncated: exceeded {limit_name}]"),
        slice.len(),
    )
}

fn fit_chars(text: &str, max_chars: usize) -> (&str, bool) {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => (&text[..idx], true),
        None => (text, false),
    }
}
