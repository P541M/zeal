//! Policy and workspace-scoped caches for code intelligence (symbol index, repo map).

use crate::config::{LspConfig, LspServerConfig, validate_lsp_server};
use crate::permissions::redact_secrets;
use crate::trust::WorkspaceTrust;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime};
use tracing::warn;
use zeal_tools::ToolError;
use zeal_tools::lsp::{ServerSpec, WorkspaceServers};
use zeal_tools::symbols::{Symbol, SymbolIndex, SymbolSearchArgs};
use zeal_workspace::{is_builtin_secret, matches_protected_glob};

const MAX_CACHED_WORKSPACES: usize = 8;
const MAX_REPO_MAP_CHARS: usize = 20_000;
const REPO_MAP_DEADLINE: Duration = Duration::from_millis(1_500);
const LOCK_RETRY: Duration = Duration::from_millis(10);
const SYMBOL_SEARCH_DEADLINE: Duration = Duration::from_secs(10);

/// Returns `true` if `rel` (workspace-relative `/` path) is a built-in secret
/// or matches one of `globs`.
pub(crate) fn is_excluded(rel: &str, globs: &[String]) -> bool {
    let normalized = rel.replace('\\', "/");
    let mut cleaned_segments: Vec<String> = Vec::new();
    for (idx, seg) in normalized.split('/').enumerate() {
        if seg.is_empty() {
            continue;
        }
        #[cfg(windows)]
        let is_drive_prefix = idx == 0
            && seg.len() == 2
            && seg.as_bytes()[0].is_ascii_alphabetic()
            && seg.as_bytes()[1] == b':';
        #[cfg(windows)]
        if !is_drive_prefix && seg.contains(':') {
            return true;
        }
        #[cfg(not(windows))]
        let _ = idx;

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
        cleaned_segments.push(lower);
    }

    let rel_lower = cleaned_segments.join("/");
    is_builtin_secret(&rel_lower)
        || globs
            .iter()
            .any(|glob| matches_protected_glob(glob, &rel_lower))
}

/// Locks `index`, but gives up at `deadline` if another session keeps it busy.
fn lock_until(
    index: &Mutex<SymbolIndex>,
    deadline: Instant,
) -> Option<MutexGuard<'_, SymbolIndex>> {
    loop {
        match index.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(_)) => {
                warn!("symbol index lock poisoned");
                return None;
            }
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_RETRY),
        }
    }
}

type SharedIndex = Arc<Mutex<SymbolIndex>>;

/// Results of a search, and whether every file was indexed.
#[derive(Debug)]
pub(crate) struct FoundSymbols {
    pub(crate) symbols: Vec<Symbol>,
    pub(crate) complete: bool,
}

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
            let deadline = Instant::now() + REPO_MAP_DEADLINE;
            let mut guard = lock_until(&index, deadline)?;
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
    ) -> Result<FoundSymbols, ToolError> {
        let Some(index) = self.get_or_create(root) else {
            return Err(ToolError::Search(
                "symbol index cache lock poisoned".to_string(),
            ));
        };
        let globs = globs.to_vec();

        tokio::task::spawn_blocking(move || {
            let deadline = Instant::now() + SYMBOL_SEARCH_DEADLINE;
            let Some(mut guard) = lock_until(&index, deadline) else {
                return Err(ToolError::Search(
                    "the symbol index is busy, try again or use search_files".to_string(),
                ));
            };
            let stats = guard.refresh(&|rel| is_excluded(rel, &globs), deadline);
            let symbols = guard.search(&args, SystemTime::now())?;
            Ok(FoundSymbols {
                symbols,
                complete: stats.complete,
            })
        })
        .await
        .unwrap_or_else(|err| {
            warn!(%err, "symbol_search task failed");
            Err(ToolError::Search(format!(
                "symbol_search task failed: {err}"
            )))
        })
    }

    /// Refreshes the workspace index and returns up to `max_results` definitions
    /// whose name matches `name` exactly, ordered by path then line number.
    pub(crate) async fn exact_symbols(
        &self,
        root: &Path,
        globs: &[String],
        name: &str,
        max_results: usize,
    ) -> Result<Vec<Symbol>, ToolError> {
        let Some(index) = self.get_or_create(root) else {
            return Err(ToolError::Search(
                "symbol index cache lock poisoned".to_string(),
            ));
        };
        let globs = globs.to_vec();
        let target = name.trim().to_string();
        if target.is_empty() {
            return Ok(Vec::new());
        }

        tokio::task::spawn_blocking(move || {
            let deadline = Instant::now() + SYMBOL_SEARCH_DEADLINE;
            let Some(mut guard) = lock_until(&index, deadline) else {
                return Err(ToolError::Search(
                    "the symbol index is busy, try again".to_string(),
                ));
            };
            let _ = guard.refresh(&|rel| is_excluded(rel, &globs), deadline);
            let mut found = guard.search(
                &SymbolSearchArgs {
                    query: target.clone(),
                    kind: None,
                    path: None,
                    max_results: Some(200),
                },
                SystemTime::now(),
            )?;
            found.retain(|sym| sym.name == target);
            found.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));
            found.truncate(max_results);
            Ok(found)
        })
        .await
        .unwrap_or_else(|err| {
            warn!(%err, "exact_symbols task failed");
            Err(ToolError::Search(format!(
                "exact_symbols task failed: {err}"
            )))
        })
    }
}

fn build_server_spec(name: &str, cfg: &LspServerConfig, from_project: bool) -> Option<ServerSpec> {
    if let Err(reason) = validate_lsp_server(name, cfg) {
        warn!("skipping invalid language server config: {reason}");
        return None;
    }
    let command = if cfg.command.is_empty() && name == "rust" {
        vec!["rust-analyzer".to_string()]
    } else {
        cfg.command.clone()
    };
    let extensions = if cfg.extensions.is_empty() && name == "rust" {
        vec!["rs".to_string()]
    } else {
        cfg.extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .collect()
    };
    let language_id = cfg
        .language_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| name.to_string(), str::to_string);
    Some(ServerSpec {
        name: name.to_string(),
        command,
        extensions,
        language_id,
        from_project,
    })
}

/// Computes the effective language server policy for a workspace.
///
/// Returns `None` when no language server may run (restricted trust state,
/// globally disabled, or disabled by a trusted project).
pub(crate) fn workspace_servers(
    global: &LspConfig,
    trust: &WorkspaceTrust,
    protected_globs: &[String],
) -> Option<WorkspaceServers> {
    if trust.state.is_restricted() {
        return None;
    }
    if !global.enabled {
        return None;
    }
    if trust.policy.lsp.enabled == Some(false) {
        return None;
    }

    let run_project_code = trust
        .policy
        .lsp
        .run_project_code
        .unwrap_or(global.run_project_code);

    let mut by_name: BTreeMap<String, ServerSpec> = BTreeMap::new();
    by_name.insert(
        "rust".to_string(),
        ServerSpec {
            name: "rust".to_string(),
            command: vec!["rust-analyzer".to_string()],
            extensions: vec!["rs".to_string()],
            language_id: "rust".to_string(),
            from_project: false,
        },
    );

    for (name, cfg) in &global.servers {
        if let Some(spec) = build_server_spec(name, cfg, false) {
            by_name.insert(name.clone(), spec);
        }
    }

    for (name, cfg) in &trust.policy.lsp.servers {
        if let Some(spec) = build_server_spec(name, cfg, true) {
            by_name.insert(name.clone(), spec);
        }
    }

    Some(WorkspaceServers {
        servers: by_name.into_values().collect(),
        run_project_code,
        protected_globs: protected_globs.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LspConfig, LspServerConfig};
    use crate::store::EventStore;
    use crate::trust::WorkspaceTrust;
    use std::collections::BTreeMap;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn waiting_for_a_busy_index_ends_at_the_deadline() {
        let index = Mutex::new(SymbolIndex::new(Path::new(".")));
        assert!(lock_until(&index, Instant::now()).is_some());
        let _busy = index.lock().expect("lock");
        let deadline = Instant::now() + Duration::from_millis(30);
        assert!(lock_until(&index, deadline).is_none());
        assert!(Instant::now() >= deadline);
    }

    fn make_trust(dir: &TempDir, project_config: Option<&str>, grant: bool) -> WorkspaceTrust {
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).expect("ws");
        let store = EventStore::open(&dir.path().join("state").join("zeal.db")).expect("db");
        if let Some(cfg) = project_config {
            fs::create_dir_all(ws.join(".zeal")).expect(".zeal");
            fs::write(ws.join(".zeal").join("config.toml"), cfg).expect("write config");
        }
        let ws_str = ws.to_string_lossy().into_owned();
        let trust = WorkspaceTrust::evaluate_in(&store, &ws_str, None, Some(dir.path()));
        if grant {
            let sha = trust.bundle_sha256.expect("sha");
            WorkspaceTrust::grant_in(&store, &ws_str, &sha, None, Some(dir.path())).expect("grant")
        } else {
            trust
        }
    }

    #[test]
    fn workspace_servers_follow_trust_and_global_switches() {
        let globs = vec!["secrets/**".to_string()];

        // 1. Restricted (Untrusted) -> None even if global is enabled.
        let dir1 = TempDir::new().expect("dir1");
        let untrusted = make_trust(&dir1, Some("[lsp]\nrun_project_code = true\n"), false);
        assert!(workspace_servers(&LspConfig::default(), &untrusted, &globs).is_none());

        // 2. Global disabled, project tries to enable -> None.
        let dir2 = TempDir::new().expect("dir2");
        let trusted_on = make_trust(&dir2, Some("[lsp]\nenabled = true\n"), true);
        let global_off = LspConfig {
            enabled: false,
            ..LspConfig::default()
        };
        assert!(workspace_servers(&global_off, &trusted_on, &globs).is_none());

        // 3. Global enabled, project switches off -> None.
        let dir3 = TempDir::new().expect("dir3");
        let trusted_off = make_trust(&dir3, Some("[lsp]\nenabled = false\n"), true);
        assert!(workspace_servers(&LspConfig::default(), &trusted_off, &globs).is_none());

        // 4. No project config (NotRequired) -> built-in rust, static profile.
        let dir4 = TempDir::new().expect("dir4");
        let plain = make_trust(&dir4, None, false);
        let ws4 = workspace_servers(&LspConfig::default(), &plain, &globs).expect("some");
        assert!(!ws4.run_project_code);
        assert_eq!(ws4.protected_globs, globs);
        assert_eq!(ws4.servers.len(), 1);
        assert_eq!(ws4.servers[0].name, "rust");
        assert_eq!(ws4.servers[0].command, vec!["rust-analyzer"]);
        assert_eq!(ws4.servers[0].extensions, vec!["rs"]);
        assert_eq!(ws4.servers[0].language_id, "rust");
        assert!(!ws4.servers[0].from_project);

        // 5. Global overrides rust and adds python; trusted project overrides rust and run_project_code.
        let dir5 = TempDir::new().expect("dir5");
        let trusted_custom = make_trust(
            &dir5,
            Some(
                r#"
[lsp]
run_project_code = true

[lsp.servers.rust]
command = ["tools/my-ra"]

[lsp.servers.ts]
command = ["typescript-language-server", "--stdio"]
extensions = ["ts", "tsx"]
"#,
            ),
            true,
        );
        let mut global_servers = BTreeMap::new();
        global_servers.insert(
            "rust".to_string(),
            LspServerConfig {
                command: vec!["global-ra".to_string()],
                extensions: Vec::new(),
                language_id: None,
            },
        );
        global_servers.insert(
            "python".to_string(),
            LspServerConfig {
                command: vec!["pyright-langserver".to_string(), "--stdio".to_string()],
                extensions: vec!["py".to_string()],
                language_id: None,
            },
        );
        let global_custom = LspConfig {
            enabled: true,
            run_project_code: false,
            servers: global_servers,
            ..LspConfig::default()
        };
        let ws5 = workspace_servers(&global_custom, &trusted_custom, &globs).expect("some");
        assert!(ws5.run_project_code);
        let rust = ws5.servers.iter().find(|s| s.name == "rust").expect("rust");
        assert_eq!(rust.command, vec!["tools/my-ra"]);
        assert_eq!(rust.extensions, vec!["rs"]);
        assert_eq!(rust.language_id, "rust");
        assert!(rust.from_project);
        let py = ws5
            .servers
            .iter()
            .find(|s| s.name == "python")
            .expect("python");
        assert_eq!(py.command, vec!["pyright-langserver", "--stdio"]);
        assert_eq!(py.extensions, vec!["py"]);
        assert_eq!(py.language_id, "python");
        assert!(!py.from_project);
        let ts = ws5.servers.iter().find(|s| s.name == "ts").expect("ts");
        assert_eq!(ts.command, vec!["typescript-language-server", "--stdio"]);
        assert_eq!(ts.extensions, vec!["ts", "tsx"]);
        assert_eq!(ts.language_id, "ts");
        assert!(ts.from_project);

        // 6. Project can switch run_project_code off even if global has it on.
        let dir6 = TempDir::new().expect("dir6");
        let trusted_no_code = make_trust(&dir6, Some("[lsp]\nrun_project_code = false\n"), true);
        let global_code_on = LspConfig {
            run_project_code: true,
            ..LspConfig::default()
        };
        let ws6 = workspace_servers(&global_code_on, &trusted_no_code, &globs).expect("some");
        assert!(!ws6.run_project_code);
    }
}
