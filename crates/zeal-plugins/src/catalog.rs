//! Plugin catalog loading built-in presets and user-installed plugins.

use crate::manifest::{MAX_MANIFEST_BYTES, Plugin, parse_manifest};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use zeal_mcp::{Origin, ValueRef, validate};
use zeal_protocol::redact_secrets;

const GITHUB_PRESET_TOML: &str = include_str!("../presets/github.toml");

/// User overrides for a plugin from `[plugins.<id>]` in global configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Override {
    pub enabled: bool,
    pub url: Option<String>,
    pub bearer_from: Option<ValueRef>,
}

/// Loaded plugins and any broken manifests encountered while scanning.
#[derive(Debug, Clone, Default)]
pub struct PluginCatalog {
    pub plugins: Vec<Plugin>,
    /// Pairs of `(id_or_dir_name, reason)` for manifests that failed to load.
    pub broken: Vec<(String, String)>,
}

impl PluginCatalog {
    /// Loads built-in presets, then scans `<config_dir>/plugins/*/plugin.toml`.
    ///
    /// Never fails as a whole: invalid or colliding plugins are recorded in
    /// [`Self::broken`] and do not affect other plugins.
    #[must_use]
    pub fn load(
        config_dir: &Path,
        overrides: &BTreeMap<String, Override>,
        server_names: &[&str],
    ) -> Self {
        let mut catalog = Self::default();
        let mut builtin_ids = BTreeSet::new();
        let mut loaded_ids = BTreeSet::new();

        // 1. Built-in presets (currently: github, off by default).
        match parse_manifest(GITHUB_PRESET_TOML, None, true, false, None) {
            Ok(mut plugin) => {
                let id = plugin.id.clone();
                builtin_ids.insert(id.clone());
                if let Err(reason) = apply_override(&mut plugin, overrides.get(&id)) {
                    catalog.broken.push((id, reason));
                } else {
                    loaded_ids.insert(id);
                    catalog.plugins.push(plugin);
                }
            }
            Err(err) => {
                catalog.broken.push(("github".to_string(), err.to_string()));
            }
        }

        // 2. Installed plugins under <config_dir>/plugins/<dir>/plugin.toml.
        let plugins_root = config_dir.join("plugins");
        let Ok(entries) = fs::read_dir(&plugins_root) else {
            return catalog;
        };

        let mut dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            dirs.push((dir_name, path));
        }
        dirs.sort_by(|a, b| a.0.cmp(&b.0));

        for (dir_name, dir_path) in dirs {
            match load_installed_plugin(
                &dir_name,
                &dir_path,
                overrides,
                &builtin_ids,
                &loaded_ids,
                server_names,
            ) {
                Ok(plugin) => {
                    loaded_ids.insert(plugin.id.clone());
                    catalog.plugins.push(plugin);
                }
                Err(reason) => {
                    catalog.broken.push((dir_name, reason));
                }
            }
        }

        catalog
    }

    /// Iterates over enabled plugins in catalog order.
    pub fn enabled(&self) -> impl Iterator<Item = &Plugin> {
        self.plugins.iter().filter(|p| p.enabled)
    }
}

fn load_installed_plugin(
    dir_name: &str,
    dir_path: &Path,
    overrides: &BTreeMap<String, Override>,
    builtin_ids: &BTreeSet<String>,
    loaded_ids: &BTreeSet<String>,
    server_names: &[&str],
) -> Result<Plugin, String> {
    if builtin_ids.contains(dir_name) {
        return Err(format!(
            "plugin id '{dir_name}' conflicts with a built-in preset"
        ));
    }
    if server_names.contains(&dir_name) {
        return Err(format!(
            "plugin id '{dir_name}' conflicts with a configured MCP server"
        ));
    }

    let manifest_path = dir_path.join("plugin.toml");
    let meta = fs::metadata(&manifest_path)
        .map_err(|_| "missing or unreadable plugin.toml".to_string())?;
    if !meta.is_file() {
        return Err("plugin.toml is not a regular file".to_string());
    }
    if meta.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(format!("manifest exceeds {MAX_MANIFEST_BYTES} bytes"));
    }

    let text = fs::read_to_string(&manifest_path)
        .map_err(|_| "failed to read plugin.toml as UTF-8".to_string())?;

    let skills_candidate = dir_path.join("skills");
    let skills_dir = skills_candidate.is_dir().then_some(skills_candidate);

    let mut plugin = parse_manifest(&text, Some(dir_name), false, true, skills_dir)
        .map_err(|err| err.to_string())?;

    if builtin_ids.contains(&plugin.id) {
        return Err(format!(
            "plugin id '{}' conflicts with a built-in preset",
            plugin.id
        ));
    }
    if server_names.contains(&plugin.id.as_str()) {
        return Err(format!(
            "plugin id '{}' conflicts with a configured MCP server",
            plugin.id
        ));
    }
    if loaded_ids.contains(&plugin.id) {
        return Err(format!("duplicate plugin id '{}'", plugin.id));
    }

    let ov = overrides.get(&plugin.id);
    apply_override(&mut plugin, ov)?;
    Ok(plugin)
}

fn apply_override(plugin: &mut Plugin, ov: Option<&Override>) -> Result<(), String> {
    let Some(ov) = ov else {
        return Ok(());
    };
    plugin.enabled = ov.enabled;
    if let Some(url) = &ov.url {
        plugin.server.url = Some(url.clone());
    }
    if let Some(bearer) = &ov.bearer_from {
        plugin.server.bearer_from = Some(bearer.clone());
    }
    validate(&plugin.id, &plugin.server, Origin::Plugin).map_err(|err| redact_secrets(&err))
}
