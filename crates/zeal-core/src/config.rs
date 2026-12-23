use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::Path;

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

/// Top-level Zeal configuration loaded from `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZealConfig {
    pub daemon: DaemonConfig,
    pub logging: LoggingConfig,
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
