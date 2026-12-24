//! Workspace symbol index, ranking, search, repository map, and AST outline.

use crate::ToolError;
use crate::fs_tools::resolve_path;
use crate::search::{build_safe_walker, format_relative_posix, is_hard_excluded_relative};
use crate::symbols::lang::{Lang, extract_file, hash_ident};
use crate::symbols::{AstOutlineArgs, PathFilter, Symbol, SymbolSearchArgs};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Maximum number of source files indexed per workspace.
pub const MAX_INDEX_FILES: usize = 5_000;
/// Maximum file size in bytes eligible for indexing or outline.
pub const MAX_INDEX_FILE_BYTES: u64 = 512 * 1024;

const DEFAULT_MAX_SEARCH_RESULTS: usize = 50;
const MAX_SEARCH_RESULTS: usize = 200;
const RECENT_WINDOW: Duration = Duration::from_secs(24 * 3600);
const MAX_RECENT_FILES_FOR_BOOST: usize = 20;

/// Summary of a [`SymbolIndex::refresh`] pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshStats {
    pub files: usize,
    pub parsed: usize,
    pub complete: bool,
}

struct FileEntry {
    size: u64,
    mtime: Option<SystemTime>,
    symbols: Vec<Symbol>,
    refs: HashSet<u64>,
}

/// Incremental, in-memory tree-sitter symbol index for a workspace.
pub struct SymbolIndex {
    root: PathBuf,
    files: BTreeMap<String, FileEntry>,
    max_files: usize,
}

impl SymbolIndex {
    /// Creates an empty index rooted at `workspace_root`.
    #[must_use]
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            root: workspace_root.to_path_buf(),
            files: BTreeMap::new(),
            max_files: MAX_INDEX_FILES,
        }
    }

    /// Walks the workspace and incrementally parses new or modified files until
    /// `deadline` is reached or all eligible files are indexed.
    pub fn refresh(&mut self, exclude: PathFilter<'_>, deadline: Instant) -> RefreshStats {
        let mut parsed = 0usize;
        let mut complete = true;
        let mut at_limit = false;
        let mut seen: HashSet<String> = HashSet::new();

        // Protection applies at once, even if this pass runs out of time.
        self.files.retain(|path, _| !exclude(path));

        let mut builder = build_safe_walker(&self.root, &self.root);
        builder.follow_links(false);

        for entry in builder.build() {
            if Instant::now() >= deadline {
                complete = false;
                break;
            }
            let Ok(entry) = entry else {
                continue;
            };
            if entry.path_is_symlink() {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let Some(lang) = Lang::from_path(path) else {
                continue;
            };
            if is_hard_excluded_relative(&self.root, path) {
                continue;
            }
            let rel = format_relative_posix(&self.root, path);
            if exclude(&rel) {
                continue;
            }
            if meta.len() > MAX_INDEX_FILE_BYTES {
                continue;
            }
            if seen.len() >= self.max_files {
                complete = false;
                at_limit = true;
                break;
            }

            let size = meta.len();
            let mtime = meta.modified().ok();
            seen.insert(rel.clone());

            if let Some(existing) = self.files.get(&rel)
                && existing.size == size
                && existing.mtime == mtime
            {
                continue;
            }

            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let Ok(content) = String::from_utf8(bytes) else {
                continue;
            };

            let extracted = extract_file(lang, &rel, &content);
            self.files.insert(
                rel,
                FileEntry {
                    size,
                    mtime,
                    symbols: extracted.symbols,
                    refs: extracted.refs,
                },
            );
            parsed += 1;
        }

        if complete || at_limit {
            self.files.retain(|path, _| seen.contains(path));
        }

        RefreshStats {
            files: self.files.len(),
            parsed,
            complete,
        }
    }

    /// Searches indexed symbols by case-insensitive name match, ranked by match
    /// quality (exact, prefix, contains) and cross-file reference score.
    pub fn search(
        &self,
        args: &SymbolSearchArgs,
        now: SystemTime,
    ) -> Result<Vec<Symbol>, ToolError> {
        let query = args.query.trim();
        if query.is_empty() {
            return Err(ToolError::InvalidArgs(
                "symbol search query must not be empty".to_string(),
            ));
        }
        let query_lower = query.to_ascii_lowercase();
        let path_filter = args
            .path
            .as_deref()
            .map(|p| p.trim().replace('\\', "/"))
            .filter(|p| !p.is_empty());
        let cap = args
            .max_results
            .unwrap_or(DEFAULT_MAX_SEARCH_RESULTS)
            .min(MAX_SEARCH_RESULTS);

        let scores = self.score_all(now);
        let mut matches: Vec<(u8, f64, &Symbol)> = Vec::new();

        for (sym, score) in scores {
            if let Some(kind) = args.kind
                && sym.kind != kind
            {
                continue;
            }
            if let Some(prefix) = path_filter.as_deref()
                && !sym.path.starts_with(prefix)
            {
                continue;
            }
            let name_lower = sym.name.to_ascii_lowercase();
            let rank = if name_lower == query_lower {
                0
            } else if name_lower.starts_with(&query_lower) {
                1
            } else if name_lower.contains(&query_lower) {
                2
            } else {
                continue;
            };
            matches.push((rank, score, sym));
        }

        matches.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.path.cmp(&b.2.path))
                .then_with(|| a.2.line.cmp(&b.2.line))
        });

        Ok(matches
            .into_iter()
            .take(cap)
            .map(|(_, _, sym)| sym.clone())
            .collect())
    }

    /// Renders a compact, ranked repository map fitting within `max_chars`.
    /// Returns `None` if the index contains no symbols or nothing fits.
    #[must_use]
    pub fn repo_map(&self, max_chars: usize, now: SystemTime) -> Option<String> {
        if max_chars == 0 || self.files.is_empty() {
            return None;
        }

        let mut scored = self.score_all(now);
        if scored.is_empty() {
            return None;
        }

        scored.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then_with(|| a.0.path.cmp(&b.0.path))
                .then_with(|| a.0.line.cmp(&b.0.line))
        });

        let mut selected: BTreeMap<&str, Vec<&Symbol>> = BTreeMap::new();
        let mut used_chars = 0usize;

        for (sym, _score) in scored {
            let line_text = format_map_line(sym);
            let is_new_file = !selected.contains_key(sym.path.as_str());
            let mut cost = line_text.len() + 1; // "\n" before symbol line
            if is_new_file {
                cost += sym.path.len();
                if !selected.is_empty() {
                    cost += 1; // "\n" separating previous file section
                }
            }

            if used_chars + cost > max_chars {
                continue;
            }
            used_chars += cost;
            selected.entry(sym.path.as_str()).or_default().push(sym);
        }

        if selected.is_empty() {
            return None;
        }

        let mut out = String::with_capacity(used_chars);
        for (idx, (path, mut syms)) in selected.into_iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(path);
            syms.sort_by_key(|s| s.line);
            for sym in syms {
                out.push('\n');
                out.push_str(&format_map_line(sym));
            }
        }

        Some(out)
    }

    fn score_all(&self, now: SystemTime) -> Vec<(&Symbol, f64)> {
        let mut def_counts: HashMap<&str, usize> = HashMap::new();
        let mut recent_files = 0usize;

        for entry in self.files.values() {
            if is_recent(entry.mtime, now) {
                recent_files += 1;
            }
            for sym in &entry.symbols {
                *def_counts.entry(sym.name.as_str()).or_insert(0) += 1;
            }
        }

        let boost_recent = recent_files <= MAX_RECENT_FILES_FOR_BOOST;

        // Precompute how many files reference each unique symbol name hash.
        let mut ref_file_counts: HashMap<u64, usize> = HashMap::new();
        for name in def_counts.keys() {
            ref_file_counts.insert(hash_ident(name), 0);
        }
        for hash in self.files.values().flat_map(|entry| &entry.refs) {
            if let Some(count) = ref_file_counts.get_mut(hash) {
                *count += 1;
            }
        }

        let mut out = Vec::new();
        for entry in self.files.values() {
            let recency_mult = if boost_recent && is_recent(entry.mtime, now) {
                2.0
            } else {
                1.0
            };
            for sym in &entry.symbols {
                let hash = hash_ident(&sym.name);
                let total_ref_files = ref_file_counts.get(&hash).copied().unwrap_or(0);
                let self_refs = usize::from(entry.refs.contains(&hash));
                let other_files = total_ref_files.saturating_sub(self_refs);
                let defs = def_counts
                    .get(sym.name.as_str())
                    .copied()
                    .unwrap_or(1)
                    .max(1);
                let score = (other_files as f64 / defs as f64) * recency_mult;
                out.push((sym, score));
            }
        }
        out
    }
}

fn is_recent(mtime: Option<SystemTime>, now: SystemTime) -> bool {
    mtime
        .and_then(|t| now.duration_since(t).ok())
        .is_some_and(|age| age <= RECENT_WINDOW)
}

fn format_map_line(sym: &Symbol) -> String {
    match &sym.container {
        Some(container) => format!("  {} {}: {}", sym.line, container, sym.signature),
        None => format!("  {} {}", sym.line, sym.signature),
    }
}

/// Extracts the AST symbol outline of a single workspace file.
pub fn ast_outline(
    workspace_root: &Path,
    args: &AstOutlineArgs,
    exclude: PathFilter<'_>,
) -> Result<Vec<Symbol>, ToolError> {
    if args.path.trim().is_empty() {
        return Err(ToolError::InvalidArgs("path must not be empty".to_string()));
    }

    let canonical_root = std::fs::canonicalize(workspace_root)
        .map_err(|err| ToolError::InvalidArgs(format!("invalid workspace root: {err}")))?;
    let resolved = resolve_path(workspace_root, &args.path);
    let canonical_file = std::fs::canonicalize(&resolved)
        .map_err(|err| ToolError::InvalidArgs(format!("cannot resolve '{}': {err}", args.path)))?;

    if !canonical_file.starts_with(&canonical_root) {
        return Err(ToolError::InvalidArgs(format!(
            "path '{}' is outside the workspace",
            args.path
        )));
    }
    if is_hard_excluded_relative(&canonical_root, &canonical_file) {
        return Err(ToolError::InvalidArgs(format!(
            "path '{}' is excluded",
            args.path
        )));
    }
    let rel = format_relative_posix(&canonical_root, &canonical_file);
    if exclude(&rel) {
        return Err(ToolError::InvalidArgs(format!(
            "path '{}' is excluded",
            args.path
        )));
    }

    let Some(lang) = Lang::from_path(&canonical_file) else {
        return Err(ToolError::InvalidArgs(format!(
            "unsupported language for '{}'",
            args.path
        )));
    };

    let meta = std::fs::metadata(&canonical_file)
        .map_err(|err| ToolError::InvalidArgs(format!("cannot stat '{}': {err}", args.path)))?;
    if !meta.is_file() {
        return Err(ToolError::InvalidArgs(format!(
            "'{}' is not a file",
            args.path
        )));
    }
    if meta.len() > MAX_INDEX_FILE_BYTES {
        return Err(ToolError::InvalidArgs(format!(
            "'{}' exceeds maximum size of {} bytes",
            args.path, MAX_INDEX_FILE_BYTES
        )));
    }

    let content = std::fs::read_to_string(&canonical_file)?;
    Ok(extract_file(lang, &rel, &content).symbols)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    #[test]
    fn deleted_files_leave_an_index_that_is_at_its_file_limit() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        for name in ["a", "b", "c", "d"] {
            let text = format!("pub struct {};\n", name.to_uppercase());
            std::fs::write(dir.path().join(format!("{name}.rs")), text).expect("write");
        }
        let mut index = SymbolIndex::new(dir.path());
        index.max_files = 2;
        assert_eq!(index.refresh(&|_| false, deadline()).files, 2);

        let gone = index.files.keys().next().cloned().expect("indexed file");
        std::fs::remove_file(dir.path().join(&gone)).expect("remove");
        let stats = index.refresh(&|_| false, deadline());
        assert_eq!(stats.files, 2);
        assert!(!index.files.contains_key(&gone));
    }
}
