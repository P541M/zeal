//! Checkpoint policy: which shadow repository serves a workspace, and who may use
//! the workspace while it is being rewound.

use crate::config::{CheckpointConfig, LiveConfig};
use crate::trust::workspace_key;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use zeal_tools::sha256_hex;
use zeal_workspace::{ShadowOptions, ShadowRepo, WorkspaceError, find_git};

/// Why a directory must not be selected automatically as a default agent workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeDefaultWorkspace {
    HomeDirectory,
    FilesystemRoot,
    ContainsStateDir,
    NotADirectory,
}

impl UnsafeDefaultWorkspace {
    /// Human-readable explanation of why this location is unsafe as a workspace.
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::HomeDirectory => {
                "Your home directory cannot be used as a project workspace because it contains personal files and settings. Open a dedicated project folder instead."
            }
            Self::FilesystemRoot => {
                "A filesystem root cannot be used as a project workspace. Open a dedicated project folder instead."
            }
            Self::ContainsStateDir => {
                "This folder contains Zeal's state directory and cannot be used as a project workspace. Open a dedicated project folder instead."
            }
            Self::NotADirectory => {
                "That path does not exist or is not a folder. Open an existing project folder instead."
            }
        }
    }
}

impl std::fmt::Display for UnsafeDefaultWorkspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.explanation())
    }
}

fn normalized_compare_key(path: &Path) -> String {
    let raw = workspace_key(path).unwrap_or_else(|_| path.to_string_lossy().into_owned());
    let normalized = raw.replace('\\', "/");
    let trimmed = if normalized.len() > 1 && !normalized.ends_with(":/") {
        normalized.trim_end_matches('/').to_string()
    } else {
        normalized
    };
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

fn is_ancestor_or_equal(ancestor: &str, child: &str) -> bool {
    if ancestor == child {
        return true;
    }
    if ancestor.ends_with('/') {
        child.starts_with(ancestor)
    } else {
        child
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// Validates whether `path` is safe to use as a default agent workspace.
pub fn check_default_workspace(
    path: &Path,
    state_dir: Option<&Path>,
) -> Result<(), UnsafeDefaultWorkspace> {
    check_default_workspace_with_home(path, dirs::home_dir().as_deref(), state_dir)
}

fn check_default_workspace_with_home(
    path: &Path,
    home_dir: Option<&Path>,
    state_dir: Option<&Path>,
) -> Result<(), UnsafeDefaultWorkspace> {
    if !path.is_dir() {
        return Err(UnsafeDefaultWorkspace::NotADirectory);
    }
    let canonical = workspace_key(path)
        .map(PathBuf::from)
        .unwrap_or_else(|_| path.to_path_buf());
    if canonical.parent().is_none() {
        return Err(UnsafeDefaultWorkspace::FilesystemRoot);
    }
    let candidate_key = normalized_compare_key(&canonical);
    if let Some(home) = home_dir
        && normalized_compare_key(home) == candidate_key
    {
        return Err(UnsafeDefaultWorkspace::HomeDirectory);
    }
    if let Some(state) = state_dir
        && is_ancestor_or_equal(&candidate_key, &normalized_compare_key(state))
    {
        return Err(UnsafeDefaultWorkspace::ContainsStateDir);
    }
    Ok(())
}

/// Held by a queued or running turn; blocks rewinding its workspace.
pub(crate) type TurnGuard = OwnedRwLockReadGuard<()>;

/// Held while rewinding; blocks new turns in the workspace.
pub(crate) type RewindGuard = OwnedRwLockWriteGuard<()>;

#[derive(Default)]
struct WorkspaceSlot {
    lock: Arc<RwLock<()>>,
    /// The open repository, with the settings it was opened with.
    repo: Mutex<Option<(CheckpointConfig, Arc<ShadowRepo>)>>,
}

/// Opens shadow repositories on demand, one per canonical workspace path.
pub(crate) struct CheckpointService {
    config: LiveConfig,
    state_dir: PathBuf,
    slots: Mutex<HashMap<String, Arc<WorkspaceSlot>>>,
}

impl CheckpointService {
    pub fn new(config: LiveConfig, state_dir: PathBuf) -> Self {
        Self {
            config,
            state_dir,
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// Registers a turn, or returns `None` while the workspace is being rewound.
    pub fn try_begin_turn(&self, workspace_root: &str) -> Option<TurnGuard> {
        let lock = Arc::clone(&self.slot(workspace_root).lock);
        lock.try_read_owned().ok()
    }

    /// Claims the workspace for a rewind, or returns `None` if any session has a
    /// turn queued or running in it.
    pub fn try_begin_rewind(&self, workspace_root: &str) -> Option<RewindGuard> {
        let lock = Arc::clone(&self.slot(workspace_root).lock);
        lock.try_write_owned().ok()
    }

    /// Returns the shadow repository of `workspace_root`, creating it on first use.
    /// Failures are not cached, so installing git takes effect without a restart.
    pub fn repo(&self, workspace_root: &str) -> Result<Arc<ShadowRepo>, WorkspaceError> {
        let slot = self.slot(workspace_root);
        let mut cached = slot.repo.lock().unwrap_or_else(|err| err.into_inner());
        let config = self.config.current().checkpoints.clone();
        // Two open repositories must not work in one directory, so changed settings wait
        // until the open one is free.
        if let Some((opened_with, repo)) = cached.as_ref()
            && (*opened_with == config || Arc::strong_count(repo) > 1)
        {
            return Ok(Arc::clone(repo));
        }
        let key = workspace_key(Path::new(workspace_root))
            .map_err(|err| WorkspaceError::Unsupported(err.to_string()))?;
        let root = PathBuf::from(&key);
        let home = dirs::home_dir().and_then(|home| workspace_key(&home).ok());
        if home.as_deref() == Some(key.as_str()) {
            return Err(WorkspaceError::Unsupported(
                "Checkpoints are disabled for your home directory because snapshotting all personal files is unsafe. Open a dedicated project folder instead."
                    .to_string(),
            ));
        }
        std::fs::create_dir_all(&self.state_dir).map_err(|source| WorkspaceError::Io {
            path: self.state_dir.clone(),
            source,
        })?;
        let state_dir = workspace_key(&self.state_dir)
            .map_err(|err| WorkspaceError::Unsupported(err.to_string()))?;
        let id: String = sha256_hex(key.as_bytes()).chars().take(32).collect();
        let repo = Arc::new(ShadowRepo::open(ShadowOptions {
            git: find_git(config.git_binary.as_deref(), &root)?,
            workspace_root: root,
            shadow_dir: Path::new(&state_dir).join("shadows").join(id),
            max_file_bytes: config.max_file_mb.saturating_mul(1024 * 1024),
        })?);
        *cached = Some((config, Arc::clone(&repo)));
        Ok(repo)
    }

    fn slot(&self, workspace_root: &str) -> Arc<WorkspaceSlot> {
        let key =
            workspace_key(Path::new(workspace_root)).unwrap_or_else(|_| workspace_root.to_string());
        let mut slots = self.slots.lock().unwrap_or_else(|err| err.into_inner());
        Arc::clone(slots.entry(key).or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn check_default_workspace_rejects_unsafe_and_allows_project_dir() {
        let home = TempDir::new().expect("home tempdir");
        let project = home.path().join("projects").join("demo");
        std::fs::create_dir_all(&project).expect("create project");
        let state = home.path().join(".local").join("state").join("zeal");
        std::fs::create_dir_all(&state).expect("create state");
        let parent_of_state = home.path().join(".local");
        let sibling_prefix = home.path().join("projects-extra");
        std::fs::create_dir_all(&sibling_prefix).expect("create sibling");

        assert_eq!(
            check_default_workspace_with_home(
                &home.path().join("missing"),
                Some(home.path()),
                Some(&state)
            ),
            Err(UnsafeDefaultWorkspace::NotADirectory)
        );
        assert_eq!(
            check_default_workspace_with_home(home.path(), Some(home.path()), Some(&state)),
            Err(UnsafeDefaultWorkspace::HomeDirectory)
        );
        let root = project.ancestors().last().expect("filesystem root");
        assert_eq!(
            check_default_workspace_with_home(root, Some(home.path()), Some(&state)),
            Err(UnsafeDefaultWorkspace::FilesystemRoot)
        );
        assert_eq!(
            check_default_workspace_with_home(&parent_of_state, Some(home.path()), Some(&state)),
            Err(UnsafeDefaultWorkspace::ContainsStateDir)
        );
        assert_eq!(
            check_default_workspace_with_home(&state, Some(home.path()), Some(&state)),
            Err(UnsafeDefaultWorkspace::ContainsStateDir)
        );
        assert_eq!(
            check_default_workspace_with_home(&project, Some(home.path()), Some(&state)),
            Ok(())
        );
        assert_eq!(
            check_default_workspace_with_home(&sibling_prefix, Some(home.path()), Some(&state)),
            Ok(())
        );
        assert!(
            UnsafeDefaultWorkspace::HomeDirectory
                .explanation()
                .contains("home directory")
        );
        assert!(
            UnsafeDefaultWorkspace::FilesystemRoot
                .explanation()
                .contains("filesystem root")
        );
        assert!(
            UnsafeDefaultWorkspace::ContainsStateDir
                .explanation()
                .contains("state directory")
        );
    }

    #[test]
    fn checkpoint_service_explains_home_directory_rejection() {
        let state = TempDir::new().expect("state tempdir");
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let service = CheckpointService::new(
            LiveConfig::new(crate::config::ZealConfig::default()),
            state.path().to_path_buf(),
        );
        let err = service
            .repo(&home.to_string_lossy())
            .err()
            .expect("home directory must be rejected");
        assert!(
            matches!(
                err,
                WorkspaceError::Unsupported(ref msg)
                    if msg.contains("home directory")
                        && msg.contains("personal files")
                        && msg.contains("project folder")
            ),
            "unexpected error: {err:?}"
        );
    }
}
