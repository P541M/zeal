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
                "it is your home directory".to_string(),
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
