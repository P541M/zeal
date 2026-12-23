use crate::CoreError;
use crate::acl::restrict_path_to_owner;
use std::ffi::OsString;
use std::path::PathBuf;

/// Environment variable overriding the Zeal config directory.
pub const ENV_CONFIG_DIR: &str = "ZEAL_CONFIG_DIR";
/// Environment variable overriding the Zeal state directory.
pub const ENV_STATE_DIR: &str = "ZEAL_STATE_DIR";
/// Environment variable overriding the Zeal daemon IPC endpoint.
pub const ENV_IPC_ENDPOINT: &str = "ZEAL_IPC_ENDPOINT";

/// Default Windows named pipe endpoint for the Zeal daemon.
#[cfg(windows)]
pub const DEFAULT_WINDOWS_PIPE: &str = r"\\.\pipe\zeal-daemon";

/// Resolved filesystem paths and IPC endpoint for Zeal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZealPaths {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub config_file: PathBuf,
    pub db_file: PathBuf,
    pub control_token_file: PathBuf,
    pub ipc_endpoint: String,
}

impl ZealPaths {
    /// Resolves paths using `ZEAL_CONFIG_DIR`, `ZEAL_STATE_DIR`, and
    /// `ZEAL_IPC_ENDPOINT` overrides when set, falling back to OS-standard
    /// user paths (`~/.config/zeal`, `~/.local/state/zeal`, and the default
    /// platform IPC endpoint).
    pub fn resolve() -> Result<Self, CoreError> {
        Self::resolve_with(|key| std::env::var_os(key), dirs::home_dir)
    }

    fn resolve_with<E, H>(get_env: E, get_home: H) -> Result<Self, CoreError>
    where
        E: Fn(&str) -> Option<OsString>,
        H: Fn() -> Option<PathBuf>,
    {
        let non_empty_env = |key: &str| get_env(key).filter(|v| !v.is_empty());

        let env_config_dir = non_empty_env(ENV_CONFIG_DIR).map(PathBuf::from);
        let env_state_dir = non_empty_env(ENV_STATE_DIR).map(PathBuf::from);

        let home = if env_config_dir.is_none() || env_state_dir.is_none() {
            Some(get_home().ok_or(CoreError::HomeDirUnavailable)?)
        } else {
            None
        };

        let config_dir = match env_config_dir {
            Some(dir) => dir,
            None => match &home {
                Some(h) => h.join(".config").join("zeal"),
                None => return Err(CoreError::HomeDirUnavailable),
            },
        };

        let state_dir = match env_state_dir {
            Some(dir) => dir,
            None => match &home {
                Some(h) => h.join(".local").join("state").join("zeal"),
                None => return Err(CoreError::HomeDirUnavailable),
            },
        };

        let ipc_endpoint = match non_empty_env(ENV_IPC_ENDPOINT) {
            Some(ep) => ep.to_string_lossy().into_owned(),
            None => default_ipc_endpoint(&state_dir),
        };

        Ok(Self::from_dirs(config_dir, state_dir, ipc_endpoint))
    }

    /// Constructs `ZealPaths` from explicit config/state directories and IPC
    /// endpoint, deriving standard filenames within those directories.
    pub fn from_dirs(config_dir: PathBuf, state_dir: PathBuf, ipc_endpoint: String) -> Self {
        let config_file = config_dir.join("config.toml");
        let db_file = state_dir.join("zeal.db");
        let control_token_file = state_dir.join("control.token");
        Self {
            config_dir,
            state_dir,
            config_file,
            db_file,
            control_token_file,
            ipc_endpoint,
        }
    }

    /// Creates `config_dir` and `state_dir` if they do not exist and restricts
    /// both directories to owner-only access.
    pub fn ensure_dirs(&self) -> Result<(), CoreError> {
        for dir in [&self.config_dir, &self.state_dir] {
            std::fs::create_dir_all(dir).map_err(|source| CoreError::Io {
                path: Some(dir.clone()),
                source,
            })?;
            restrict_path_to_owner(dir)?;
        }
        Ok(())
    }
}

#[cfg(windows)]
fn default_ipc_endpoint(_state_dir: &std::path::Path) -> String {
    DEFAULT_WINDOWS_PIPE.to_string()
}

#[cfg(not(windows))]
fn default_ipc_endpoint(state_dir: &std::path::Path) -> String {
    state_dir.join("daemon.sock").to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_uses_defaults_from_home() {
        let home = PathBuf::from("/fake/home");
        let paths = ZealPaths::resolve_with(|_| None, || Some(home.clone())).expect("resolve");
        assert_eq!(paths.config_dir, home.join(".config").join("zeal"));
        assert_eq!(
            paths.state_dir,
            home.join(".local").join("state").join("zeal")
        );
        assert_eq!(paths.config_file, paths.config_dir.join("config.toml"));
        assert_eq!(paths.db_file, paths.state_dir.join("zeal.db"));
        assert_eq!(
            paths.control_token_file,
            paths.state_dir.join("control.token")
        );
        #[cfg(windows)]
        assert_eq!(paths.ipc_endpoint, DEFAULT_WINDOWS_PIPE);
        #[cfg(not(windows))]
        assert_eq!(
            paths.ipc_endpoint,
            paths.state_dir.join("daemon.sock").to_string_lossy()
        );
    }

    #[test]
    fn resolve_honors_env_overrides() {
        let paths = ZealPaths::resolve_with(
            |key| match key {
                ENV_CONFIG_DIR => Some(OsString::from("/custom/cfg")),
                ENV_STATE_DIR => Some(OsString::from("/custom/state")),
                ENV_IPC_ENDPOINT => Some(OsString::from("custom-endpoint")),
                _ => None,
            },
            || None,
        )
        .expect("resolve with all overrides should not require home");

        assert_eq!(paths.config_dir, PathBuf::from("/custom/cfg"));
        assert_eq!(paths.state_dir, PathBuf::from("/custom/state"));
        assert_eq!(paths.ipc_endpoint, "custom-endpoint");
    }

    #[test]
    fn resolve_errors_when_home_unavailable() {
        let err = ZealPaths::resolve_with(|_| None, || None).expect_err("should fail");
        assert!(matches!(err, CoreError::HomeDirUnavailable));
    }
}
