//! Reads and replaces `config.toml` while the engine runs.

use crate::CoreError;
use crate::acl::replace_owner_only_file;
use crate::config::ZealConfig;
use crate::trust::is_link;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use zeal_protocol::redact_secrets;
use zeal_tools::sha256_hex;

/// Largest accepted size of `config.toml` when it is changed through the engine.
const MAX_SETTINGS_BYTES: usize = 256 * 1024;

/// The text of the file at `path`, empty if there is none, and its hash.
pub(crate) fn read(path: &Path) -> Result<(String, String), CoreError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(CoreError::Io {
                path: Some(path.to_path_buf()),
                source,
            });
        }
    };
    let hash = sha256_hex(raw.as_bytes());
    Ok((raw, hash))
}

/// Replaces the file at `path` with `raw` if that is a valid configuration without
/// secrets, and if the file is still the one with the hash `expected`.
///
/// On an error, whose text never repeats a value of `raw`, the file is unchanged.
pub(crate) fn save(path: &Path, raw: &str, expected: Option<&str>) -> Result<ZealConfig, String> {
    if raw.len() > MAX_SETTINGS_BYTES {
        return Err(format!(
            "the settings are larger than {} KiB",
            MAX_SETTINGS_BYTES / 1024
        ));
    }
    let redacted = redact_secrets(raw);
    if redacted != raw {
        let line = raw
            .lines()
            .zip(redacted.lines())
            .position(|(raw, redacted)| raw != redacted)
            .map_or(String::new(), |index| format!(" in line {}", index + 1));
        return Err(format!(
            "the settings seem to contain a secret{line}; keep API keys in the keychain or in \
             environment variables"
        ));
    }
    let config = ZealConfig::parse(path, raw).map_err(|err| err.to_string())?;

    if fs::symlink_metadata(path).is_ok_and(|meta| is_link(&meta) || !meta.is_file()) {
        return Err(format!(
            "'{}' is not a regular file; edit the file it stands for",
            path.display()
        ));
    }
    if let Some(expected) = expected {
        let (_, current) = read(path).map_err(|err| err.to_string())?;
        if !current.eq_ignore_ascii_case(expected.trim()) {
            return Err(
                "the settings file has changed in the meantime; reload it and try again"
                    .to_string(),
            );
        }
    }
    replace_owner_only_file(path, raw.as_bytes()).map_err(|err| err.to_string())?;
    Ok(config)
}

/// Settings that are read only when Zeal starts, and that differ between `started` and
/// `now`.
pub(crate) fn restart_required(started: &ZealConfig, now: &ZealConfig) -> Vec<String> {
    let mut names = Vec::new();
    if started.logging.level != now.logging.level {
        names.push("logging.level".to_string());
    }
    if started.daemon.idle_shutdown_secs != now.daemon.idle_shutdown_secs {
        names.push("daemon.idle_shutdown_secs".to_string());
    }
    names
}
