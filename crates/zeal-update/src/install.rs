//! Downloading, verifying, locking, replacing, and cleaning up Zeal binaries.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use semver::Version;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::UpdateError;
use crate::manifest::{Artifact, validate_artifact};
use crate::source::{IDLE_TIMEOUT, ReleaseSource};

const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const STALE_LOCK_AGE: Duration = Duration::from_secs(3600);
const LOCK_FILE_NAME: &str = "zeal-update.lock";

/// Advisory lock file preventing concurrent updates in the same directory.
#[derive(Debug)]
pub struct UpdateLock {
    path: PathBuf,
}

impl UpdateLock {
    /// Acquires `zeal-update.lock` in `dir`, taking over a lock older than 1 hour.
    pub fn acquire(dir: &Path) -> Result<Self, UpdateError> {
        let lock_path = dir.join(LOCK_FILE_NAME);
        match try_create_lock(&lock_path) {
            Ok(()) => Ok(Self { path: lock_path }),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_stale_lock(&lock_path) {
                    let _ = std::fs::remove_file(&lock_path);
                    try_create_lock(&lock_path).map_err(|e| {
                        if e.kind() == std::io::ErrorKind::AlreadyExists {
                            UpdateError::Busy
                        } else if e.kind() == std::io::ErrorKind::PermissionDenied {
                            UpdateError::NotWritable(dir.to_path_buf())
                        } else {
                            UpdateError::Install(format!("failed to create update lock: {e}"))
                        }
                    })?;
                    Ok(Self { path: lock_path })
                } else {
                    Err(UpdateError::Busy)
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(UpdateError::NotWritable(dir.to_path_buf()))
            }
            Err(err) => Err(UpdateError::Install(format!(
                "failed to create update lock: {err}"
            ))),
        }
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn try_create_lock(path: &Path) -> std::io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let _ = writeln!(file, "{}", std::process::id());
    Ok(())
}

fn is_stale_lock(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age >= STALE_LOCK_AGE,
        Err(_) => false,
    }
}

/// Downloads `artifact` into `dir` while verifying exact byte count and SHA-256 hash.
///
/// Any failure removes the temporary file before returning an error.
pub async fn download(
    source: &dyn ReleaseSource,
    version: &Version,
    artifact: &Artifact,
    dir: &Path,
) -> Result<PathBuf, UpdateError> {
    validate_artifact(version, artifact)?;

    let tmp_path = dir.join(format!(".zeal-update-{version}.tmp"));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp_path)
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                UpdateError::NotWritable(dir.to_path_buf())
            } else {
                UpdateError::Install(format!(
                    "failed to open temporary file {}: {e}",
                    tmp_path.display()
                ))
            }
        })?;

    let result = download_into_file(source, version, artifact, &mut file).await;
    drop(file);

    if let Err(err) = result {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))
        {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(UpdateError::Install(format!(
                "failed to set executable permissions: {e}"
            )));
        }
    }

    Ok(tmp_path)
}

async fn download_into_file(
    source: &dyn ReleaseSource,
    version: &Version,
    artifact: &Artifact,
    file: &mut tokio::fs::File,
) -> Result<(), UpdateError> {
    let mut stream = source.artifact(version, &artifact.file).await?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = vec![0u8; 32 * 1024];

    loop {
        let read_res = tokio::time::timeout(IDLE_TIMEOUT, stream.read(&mut buf))
            .await
            .map_err(|_| UpdateError::Network("timed out waiting for download data".to_string()))?;

        let n = read_res.map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut {
                UpdateError::Network(e.to_string())
            } else {
                UpdateError::BadDownload(format!("stream read failed: {e}"))
            }
        })?;

        if n == 0 {
            break;
        }

        total = total.saturating_add(n as u64);
        if total > artifact.size {
            return Err(UpdateError::BadDownload(format!(
                "download exceeded announced size of {} bytes",
                artifact.size
            )));
        }

        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .await
            .map_err(|e| UpdateError::Install(format!("failed writing download: {e}")))?;
    }

    if total != artifact.size {
        return Err(UpdateError::BadDownload(format!(
            "download size mismatch: got {total} bytes, expected {}",
            artifact.size
        )));
    }

    let digest = hasher.finalize();
    let mut actual_hex = String::with_capacity(64);
    for b in digest {
        actual_hex.push_str(&format!("{b:02x}"));
    }
    if !actual_hex.eq_ignore_ascii_case(&artifact.sha256) {
        return Err(UpdateError::BadDownload(
            "downloaded file SHA-256 digest does not match manifest".to_string(),
        ));
    }

    file.flush()
        .await
        .map_err(|e| UpdateError::Install(format!("failed flushing download: {e}")))?;
    file.sync_all()
        .await
        .map_err(|e| UpdateError::Install(format!("failed syncing download: {e}")))?;

    Ok(())
}

/// Runs `<path> --version` (10 s timeout) and verifies it reports `version`.
pub async fn verify_program(path: &Path, version: &Version) -> Result<(), UpdateError> {
    let child = tokio::process::Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| UpdateError::Install(format!("failed to start downloaded program: {e}")))?;

    let output = tokio::time::timeout(VERIFY_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| UpdateError::Install("downloaded program --version timed out".to_string()))?
        .map_err(|e| UpdateError::Install(format!("failed waiting for downloaded program: {e}")))?;

    if !output.status.success() {
        return Err(UpdateError::Install(format!(
            "downloaded program exited with status {}",
            output.status
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let matches = stdout.split_whitespace().any(|tok| {
        let cleaned = tok.trim_start_matches('v');
        Version::parse(cleaned).ok().as_ref() == Some(version)
    });

    if !matches {
        return Err(UpdateError::Install(format!(
            "downloaded program reported {:?}, expected version {version}",
            stdout.trim()
        )));
    }

    Ok(())
}

/// Replaces `exe` with `new`, keeping the old executable aside on Windows and rolling back on error.
pub fn replace_program(new: &Path, exe: &Path) -> Result<(), UpdateError> {
    #[cfg(windows)]
    {
        let exe_name = exe
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| UpdateError::Install("invalid executable path".to_string()))?;
        let backup = exe.with_file_name(format!("{exe_name}.old-{}", std::process::id()));

        std::fs::rename(exe, &backup).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                UpdateError::NotWritable(exe.parent().unwrap_or(exe).to_path_buf())
            } else {
                UpdateError::Install(format!("failed moving current executable aside: {e}"))
            }
        })?;

        if let Err(err) = std::fs::rename(new, exe) {
            match std::fs::rename(&backup, exe) {
                Ok(()) => {
                    return Err(UpdateError::RolledBack(format!(
                        "failed installing new executable ({err}); restored previous version"
                    )));
                }
                Err(undo_err) => {
                    return Err(UpdateError::Install(format!(
                        "failed installing new executable ({err}) and failed restoring backup ({undo_err})"
                    )));
                }
            }
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        if let Ok(meta) = std::fs::metadata(exe) {
            let _ = std::fs::set_permissions(new, meta.permissions());
        }
        std::fs::rename(new, exe).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                UpdateError::NotWritable(exe.parent().unwrap_or(exe).to_path_buf())
            } else {
                UpdateError::Install(format!("failed replacing executable: {e}"))
            }
        })
    }
}

/// Removes `<exe>.old-<digits>` files next to `exe`, returning how many were deleted.
pub fn remove_old_programs(exe: &Path) -> usize {
    let Some(parent) = exe.parent() else {
        return 0;
    };
    let Some(exe_name) = exe.file_name().and_then(|n| n.to_str()) else {
        return 0;
    };
    let prefix = format!("{exe_name}.old-");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return 0;
    };

    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(suffix) = name_str.strip_prefix(&prefix) else {
            continue;
        };
        if !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}
