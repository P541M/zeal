//! Core session state, event store, config, and orchestration engine for Zeal.

pub mod acl;
pub mod config;
pub mod paths;

use std::path::PathBuf;
use thiserror::Error;

pub use acl::{restrict_path_to_owner, write_owner_only_file};
pub use config::{DaemonConfig, LoggingConfig, ZealConfig};
pub use paths::ZealPaths;
pub use zeal_protocol::PROTOCOL_VERSION;

/// Errors returned by `zeal-core` operations.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Failed to parse a TOML configuration file.
    #[error("failed to parse config file '{}': {source}", path.display())]
    ConfigParse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },

    /// Filesystem or other I/O error.
    #[error(
        "I/O error{}: {source}",
        path.as_ref()
            .map(|p| format!(" at '{}'", p.display()))
            .unwrap_or_default()
    )]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    /// Failed to apply or verify owner-only filesystem ACLs.
    #[error("ACL error: {0}")]
    Acl(String),

    /// Could not determine the current user's home directory.
    #[error("unable to determine user home directory")]
    HomeDirUnavailable,
}
