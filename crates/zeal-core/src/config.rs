use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::Path;
use zeal_protocol::AutonomyMode;

/// Default daemon idle shutdown timeout in seconds (5 minutes).
pub const DEFAULT_IDLE_SHUTDOWN_SECS: u64 = 300;

/// Daemon lifecycle configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    /// Seconds of inactivity with no attached clients before the daemon shuts
    /// down automatically. `None` disables idle shutdown. Defaults to
    /// `Some(300)` (5 minutes).
    pub idle_shutdown_secs: Option<u64>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            idle_shutdown_secs: Some(DEFAULT_IDLE_SHUTDOWN_SECS),
        }
    }
}

/// Diagnostic logging configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    /// Minimum log level filter (e.g. `"error"`, `"warn"`, `"info"`, `"debug"`,
    /// `"trace"`). Defaults to `"info"`.
    pub level: String,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
        }
    }
}

/// Permission broker policy configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionsConfig {
    /// Default autonomy mode assigned to newly created sessions when not specified.
    pub default_mode: AutonomyMode,
    /// Command prefixes auto-allowed in `AutoWorkspace` mode (unless chained/redirected
    /// or matching `shell_denylist`).
    pub shell_allowlist: Vec<String>,
    /// Command patterns always denied by the broker across modes.
    pub shell_denylist: Vec<String>,
    /// Additional protected path globs (filename or relative path suffix patterns)
    /// that must never be auto-approved.
    pub extra_protected_globs: Vec<String>,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        Self {
            default_mode: AutonomyMode::Supervised,
            shell_allowlist: vec![
                "cargo test".to_string(),
                "cargo check".to_string(),
                "cargo clippy".to_string(),
                "cargo fmt".to_string(),
                "git status".to_string(),
                "git diff".to_string(),
                "git log".to_string(),
            ],
            shell_denylist: vec![
                "rm -rf /".to_string(),
                "git push --force".to_string(),
                "git reset --hard".to_string(),
            ],
            extra_protected_globs: Vec::new(),
        }
    }
}

/// Top-level Zeal configuration loaded from `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZealConfig {
    pub daemon: DaemonConfig,
    pub logging: LoggingConfig,
    pub permissions: PermissionsConfig,
}

impl ZealConfig {
    /// Loads configuration from `path`, returning `ZealConfig::default()` if
    /// the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, CoreError> {
        let raw = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(CoreError::Io {
                    path: Some(path.to_path_buf()),
                    source,
                });
            }
        };

        toml::from_str(&raw).map_err(|source| CoreError::ConfigParse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })
    }
}
