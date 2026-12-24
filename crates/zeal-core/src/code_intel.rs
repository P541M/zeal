//! Policy and workspace-scoped caches for code intelligence (symbol index, repo map).

use crate::permissions::redact_secrets;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tracing::warn;
use zeal_tools::ToolError;
use zeal_tools::symbols::{Symbol, SymbolIndex, SymbolSearchArgs};
use zeal_workspace::matches_protected_glob;

const MAX_CACHED_WORKSPACES: usize = 8;
const MAX_REPO_MAP_CHARS: usize = 20_000;
const REPO_MAP_DEADLINE: Duration = Duration::from_millis(1_500);
const SYMBOL_SEARCH_DEADLINE: Duration = Duration::from_secs(10);

/// Returns `true` if `rel` (workspace-relative `/` path) is a built-in secret
/// or matches one of `globs`.
pub(crate) fn is_excluded(rel: &str, globs: &[String]) -> bool {
    let normalized = rel.replace('\\', "/");
    for seg in normalized.split('/') {
        if seg.is_empty() {
            continue;
        }
        let lower = seg.to_ascii_lowercase();
        #[cfg(windows)]
        let lower = lower.trim_end_matches(['.', ' ']).to_string();
        if lower == ".git"
            || lower == ".zeal"
            || lower == ".env"
            || lower.starts_with(".env.")
            || lower.ends_with(".pem")
            || lower.ends_with(".key")
        {
            return true;
        }
    }

    let rel_lower = normalized.to_ascii_lowercase();
    globs
        .iter()
        .any(|glob| matches_protected_glob(glob, &rel_lower))
}

type SharedIndex = Arc<Mutex<SymbolIndex>>;

struct CachedIndex {
    last_used: u64,
    index: SharedIndex,
}

/// Workspace-scoped LRU cache of [`SymbolIndex`] instances (at most 8).
#[derive(Default)]
pub(crate) struct SymbolIndexes {
    clock: AtomicU64,
    entries: Mutex<HashMap<PathBuf, CachedIndex>>,
}

impl SymbolIndexes {
    fn get_or_create(&self, root: &Path) -> Option<SharedIndex> {
        let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let tick = self.clock.fetch_add(1, Ordering::Relaxed);
        let Ok(mut map) = self.entries.lock() else {
            warn!("symbol index cache lock poisoned");
            return None;
        };

        if let Some(entry) = map.get_mut(&key) {
            entry.last_used = tick;
            return Some(Arc::clone(&entry.index));
        }

        if map.len() >= MAX_CACHED_WORKSPACES
            && let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }

        let index = Arc::new(Mutex::new(SymbolIndex::new(&key)));
        map.insert(
            key,
            CachedIndex {
                last_used: tick,
                index: Arc::clone(&index),
            },
        );
        Some(index)
    }

    /// Refreshes the workspace index within the turn-start deadline and renders
    /// the redacted `## Repository Map` section, or `None` if empty.
    pub(crate) async fn repo_map(
        &self,
        root: &Path,
        globs: &[String],
        max_chars: usize,
    ) -> Option<String> {
        let budget = max_chars.min(MAX_REPO_MAP_CHARS);
        if budget == 0 {
            return None;
        }
        let index = self.get_or_create(root)?;
        let globs = globs.to_vec();

        let result = tokio::task::spawn_blocking(move || {
            let Ok(mut guard) = index.lock() else {
                warn!("symbol index lock poisoned while building repo map");
                return None;
            };
            let deadline = Instant::now() + REPO_MAP_DEADLINE;
            let stats = guard.refresh(&|rel| is_excluded(rel, &globs), deadline);
            let body = guard.repo_map(budget, SystemTime::now())?;
            let redacted = redact_secrets(&body);
            let partial = if stats.complete {
                ""
            } else {
                " The index is still being built."
            };
            Some(format!(
                "## Repository Map\nMost used symbols, by file and line. Not complete: use `symbol_search` and `ast_outline` for more.{partial}\n\n{redacted}"
            ))
        })
        .await;

        match result {
            Ok(map) => map,
            Err(err) => {
                warn!(%err, "repo map task failed");
                None
            }
        }
    }

    /// Refreshes the workspace index within the tool deadline and runs `search`.
    pub(crate) async fn search(
        &self,
        root: &Path,
        globs: &[String],
        args: SymbolSearchArgs,
    ) -> Result<Vec<Symbol>, ToolError> {
        let Some(index) = self.get_or_create(root) else {
            return Err(ToolError::Search(
                "symbol index cache lock poisoned".to_string(),
            ));
        };
        let globs = globs.to_vec();

        tokio::task::spawn_blocking(move || {
            let Ok(mut guard) = index.lock() else {
                warn!("symbol index lock poisoned during symbol_search");
                return Err(ToolError::Search("symbol index lock poisoned".to_string()));
            };
            let deadline = Instant::now() + SYMBOL_SEARCH_DEADLINE;
            let _ = guard.refresh(&|rel| is_excluded(rel, &globs), deadline);
            guard.search(&args, SystemTime::now())
        })
        .await
        .unwrap_or_else(|err| {
            warn!(%err, "symbol_search task failed");
            Err(ToolError::Search(format!(
                "symbol_search task failed: {err}"
            )))
        })
    }
}
