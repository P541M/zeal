//! Secret-safe, `.gitignore`/`.zealignore`-aware in-process ripgrep search and file listing.

use crate::ToolError;
use crate::fs_tools::resolve_path;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::SearcherBuilder;
use grep_searcher::sinks::UTF8;
use ignore::{DirEntry, WalkBuilder};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

const DEFAULT_MAX_SEARCH_RESULTS: usize = 200;
const DEFAULT_MAX_LIST_RESULTS: usize = 500;

/// Arguments for [`search_files`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchFilesArgs {
    pub query: String,
    pub path: Option<String>,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub case_insensitive: bool,
    pub max_results: Option<usize>,
}

/// Single line match returned by [`search_files`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatch {
    pub path: String,
    pub line_number: u64,
    pub line_text: String,
}

/// Arguments for [`list_files`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListFilesArgs {
    pub path: Option<String>,
    pub max_results: Option<usize>,
}

/// Searches workspace files using in-process `ripgrep`, respecting `.gitignore`
/// and `.zealignore`, and hard-excluding `.git`, `.zeal`, `.env*`, `*.pem`, and `*.key`.
pub fn search_files(
    workspace_root: &Path,
    args: &SearchFilesArgs,
) -> Result<Vec<SearchMatch>, ToolError> {
    if args.query.is_empty() {
        return Err(ToolError::InvalidArgs(
            "search query must not be empty".to_string(),
        ));
    }

    let search_root = args
        .path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|p| resolve_path(workspace_root, p))
        .unwrap_or_else(|| workspace_root.to_path_buf());

    if is_hard_excluded_relative(workspace_root, &search_root) {
        return Ok(Vec::new());
    }

    let pattern = if args.regex {
        args.query.clone()
    } else {
        escape_regex_literal(&args.query)
    };

    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(args.case_insensitive)
        .build(&pattern)
        .map_err(|err| ToolError::Search(format!("invalid search pattern: {err}")))?;

    let cap = args.max_results.unwrap_or(DEFAULT_MAX_SEARCH_RESULTS);
    let mut results = Vec::new();
    let mut searcher = SearcherBuilder::new().build();

    for entry in build_safe_walker(workspace_root, &search_root).build() {
        if results.len() >= cap {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let file_path = entry.path();
        if is_hard_excluded_relative(workspace_root, file_path) {
            continue;
        }
        let rel = format_relative_posix(workspace_root, file_path);

        let _ = searcher.search_path(
            &matcher,
            file_path,
            UTF8(|line_num, line_text| {
                if results.len() >= cap {
                    return Ok(false);
                }
                results.push(SearchMatch {
                    path: rel.clone(),
                    line_number: line_num,
                    line_text: line_text.trim_end_matches(['\r', '\n']).to_string(),
                });
                Ok(results.len() < cap)
            }),
        );
    }

    Ok(results)
}

/// Lists workspace files respecting `.gitignore`, `.zealignore`, and hard secret
/// exclusions (`.git`, `.zeal`, `.env*`, `*.pem`, `*.key`).
pub fn list_files(workspace_root: &Path, args: &ListFilesArgs) -> Result<Vec<String>, ToolError> {
    let search_root = args
        .path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|p| resolve_path(workspace_root, p))
        .unwrap_or_else(|| workspace_root.to_path_buf());

    if is_hard_excluded_relative(workspace_root, &search_root) {
        return Ok(Vec::new());
    }

    let cap = args.max_results.unwrap_or(DEFAULT_MAX_LIST_RESULTS);
    let mut files = Vec::new();

    for entry in build_safe_walker(workspace_root, &search_root).build() {
        if files.len() >= cap {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let file_path = entry.path();
        if is_hard_excluded_relative(workspace_root, file_path) {
            continue;
        }
        files.push(format_relative_posix(workspace_root, file_path));
    }

    files.sort();
    Ok(files)
}

pub(crate) fn build_safe_walker(workspace_root: &Path, root: &Path) -> WalkBuilder {
    let ws = workspace_root.to_path_buf();
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .add_custom_ignore_filename(".zealignore")
        .filter_entry(move |entry| !is_excluded_entry(&ws, entry));
    builder
}

fn is_excluded_entry(workspace_root: &Path, entry: &DirEntry) -> bool {
    is_hard_excluded_relative(workspace_root, entry.path())
}

pub(crate) fn is_hard_excluded_relative(workspace_root: &Path, path: &Path) -> bool {
    let check_path = path.strip_prefix(workspace_root).unwrap_or(path);
    for comp in check_path.components() {
        if let Component::Normal(os_name) = comp {
            let Some(name) = os_name.to_str() else {
                // Fail closed on non-UTF-8 names.
                return true;
            };
            if is_excluded_name(name) {
                return true;
            }
        }
    }
    false
}

fn is_excluded_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    #[cfg(windows)]
    let lower = lower.trim_end_matches(['.', ' ']).to_string();

    lower == ".git"
        || lower == ".zeal"
        || lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
}

pub(crate) fn format_relative_posix(workspace_root: &Path, path: &Path) -> String {
    path.strip_prefix(workspace_root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}
