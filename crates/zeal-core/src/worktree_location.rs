//! Where new Git worktrees go, and whether a recorded one can still be used.

use crate::config::{LiveConfig, check_root_form};
use crate::permissions::{canonicalize_with_ancestors, path_starts_with};
use crate::sandbox::{SECRET_HOME_PATHS, mcp_server_dir, sandbox_temp_root};
use crate::trust::FILES_IN_ALL_PARENTS;
use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock};
use uuid::Uuid;
use zeal_protocol::WorktreeLocation;
use zeal_workspace::{GitBinary, WorktreeInfo, WorktreeManager, find_git, leads_through_link};

/// What the engine, the subagents, and the task queue share to make worktrees.
#[derive(Debug)]
pub(crate) struct WorktreeLocations {
    config: LiveConfig,
    state_dir: PathBuf,
    config_dir: RwLock<Option<PathBuf>>,
}

impl WorktreeLocations {
    pub(crate) fn new(config: LiveConfig, state_dir: PathBuf) -> Self {
        Self {
            config,
            state_dir,
            config_dir: RwLock::default(),
        }
    }

    pub(crate) fn set_config_dir(&self, dir: PathBuf) {
        *self
            .config_dir
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(dir);
    }

    /// Zeal's configuration folder, if the engine has one.
    pub(crate) fn config_dir(&self) -> Option<PathBuf> {
        self.config_dir
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Checks a folder that the user chose for worktrees, and returns it without links.
    /// Writes nothing.
    pub(crate) fn check_root(&self, root: &Path) -> Result<PathBuf, String> {
        if !root.is_dir() {
            return Err(format!(
                "the worktree folder {} is not an existing folder",
                root.display()
            ));
        }
        let root = canonicalize_with_ancestors(root);
        // A mapped drive or a link can lead to what may not be written in the settings.
        check_root_form(&root)
            .map_err(|err| format!("the worktree folder leads elsewhere: {err}"))?;
        if let Some(repo) = root.ancestors().find(|dir| dir.join(".git").exists()) {
            return Err(format!(
                "the worktree folder cannot be inside the Git repository {}",
                repo.display()
            ));
        }
        let mut forbidden = vec![
            self.state_dir.clone(),
            sandbox_temp_root(&self.state_dir),
            mcp_server_dir(&self.state_dir),
        ];
        forbidden.extend(
            self.config_dir
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        );
        if let Some(home) = dirs::home_dir() {
            forbidden.extend(SECRET_HOME_PATHS.iter().map(|rel| home.join(rel)));
        }
        for private in forbidden.iter().map(|dir| canonicalize_with_ancestors(dir)) {
            if path_starts_with(&root, &private) || path_starts_with(&private, &root) {
                return Err(format!(
                    "the worktree folder overlaps {}, which holds private files",
                    private.display()
                ));
            }
        }
        Ok(root)
    }

    /// [`Self::check_root`], and whether folders can be made in it.
    pub(crate) fn check_writable_root(&self, root: &Path) -> Result<PathBuf, String> {
        let root = self.check_root(root)?;
        let probe = root.join(format!(".zeal-probe-{}", Uuid::new_v4().simple()));
        std::fs::create_dir(&probe)
            .and_then(|()| std::fs::remove_dir(&probe))
            .map_err(|err| format!("the worktree folder is not writable: {err}"))?;
        Ok(root)
    }

    /// Makes a worktree of the repository of `workspace_root` where the settings say.
    ///
    /// A chosen folder that cannot be used fails. Nothing is made elsewhere instead.
    pub(crate) fn create(
        &self,
        git: GitBinary,
        workspace_root: &Path,
        session_short: &str,
        id: &str,
        from: Option<&str>,
    ) -> Result<(WorktreeInfo, WorktreeManager), String> {
        let manager = WorktreeManager::new(git, workspace_root.to_path_buf())
            .map_err(|err| err.to_string())?;
        let manager = match &self.config.current().worktrees.root {
            None => manager,
            Some(root) => {
                if !root.is_dir() {
                    return Err(format!(
                        "the worktree folder {} is not available. Reconnect it or reset the \
                         location in Settings.",
                        root.display()
                    ));
                }
                let canonical = self
                    .check_writable_root(root)
                    .map_err(|err| format!("{err}. Change or reset it in Settings."))?;
                let manager = manager.with_root(Some(canonical));
                check_new_dir(root, &manager.worktrees_dir(), workspace_root)?;
                manager
            }
        };
        let info = manager
            .create_from(session_short, id, from)
            .map_err(|err| err.to_string())?;
        Ok((info, manager))
    }

    /// What the settings pages show about new worktrees of `workspace_root`.
    pub(crate) fn describe(&self, workspace_root: &Path) -> WorktreeLocation {
        let config = self.config.current();
        let configured = config.worktrees.root.clone();
        let manager = find_git(config.checkpoints.git_binary.as_deref(), workspace_root)
            .and_then(|git| WorktreeManager::new(git, workspace_root.to_path_buf()))
            .ok();
        let default_dir = manager.as_ref().map(WorktreeManager::default_worktrees_dir);
        let (effective_dir, problem) = match &configured {
            None => (default_dir.clone(), None),
            Some(root) => match self.check_root(root) {
                Ok(canonical) => match manager.map(|m| m.with_root(Some(canonical.clone()))) {
                    Some(manager) => {
                        let dir = manager.worktrees_dir();
                        let problem = check_new_dir(root, &dir, workspace_root).err();
                        (Some(dir), problem)
                    }
                    None => (Some(canonical), None),
                },
                Err(problem) => (Some(root.clone()), Some(problem)),
            },
        };
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        WorktreeLocation {
            configured_root: configured.map(text),
            default_dir: default_dir.map(text),
            effective_dir: effective_dir.map(text),
            problem,
        }
    }
}

/// [`check_parents`] for the folder of a repository, `dir`, also with the root as written,
/// which may lead through a link.
fn check_new_dir(written_root: &Path, dir: &Path, workspace_root: &Path) -> Result<(), String> {
    check_parents(dir, workspace_root)?;
    dir.file_name().map_or(Ok(()), |name| {
        check_parents(&written_root.join(name), workspace_root)
    })
}

/// External agents read some files from every folder above the one they work in. A folder
/// that is not also above the workspace is not covered by the trust that the user granted.
fn check_parents(dir: &Path, workspace_root: &Path) -> Result<(), String> {
    let workspace = canonicalize_with_ancestors(workspace_root);
    for above in dir.ancestors() {
        if path_starts_with(&workspace, &canonicalize_with_ancestors(above)) {
            continue;
        }
        for name in FILES_IN_ALL_PARENTS {
            let file = above.join(name);
            if file.symlink_metadata().is_ok() {
                return Err(format!(
                    "{} is above the worktree folder, and agents would read it",
                    file.display()
                ));
            }
        }
    }
    Ok(())
}

/// Checks, before the worktree at `path` is used, that it is still the folder that was made.
pub(crate) fn verify_worktree_path(path: &Path, workspace_root: &Path) -> Result<(), String> {
    // A link could lead an agent to a place that somebody else chose.
    if leads_through_link(path) {
        return Err(format!(
            "the worktree {} leads through a link; refusing to use it",
            path.display()
        ));
    }
    match path.parent() {
        Some(dir) if !dir.ends_with(Path::new(".zeal").join("worktrees")) => {
            check_parents(dir, workspace_root)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn roots_in_repositories_or_beside_private_files_are_refused() {
        let temp = TempDir::new().expect("tempdir");
        let dir = |name: &str| {
            let dir = temp.path().join(name);
            std::fs::create_dir_all(&dir).expect("mkdir");
            dir
        };
        let state = dir("home/state");
        let locations = WorktreeLocations::new(LiveConfig::default(), state.clone());
        dir("repo/.git");
        let file = temp.path().join("file");
        std::fs::write(&file, "").expect("write");
        let mut refused = vec![
            dir("repo/inner"),
            state,
            dir("home"),
            temp.path().join("missing"),
            file,
        ];
        refused.extend(dirs::home_dir().map(|home| home.join(".ssh")));
        for root in &refused {
            assert!(locations.check_root(root).is_err(), "{}", root.display());
        }
        let good = dir("worktrees");
        assert!(locations.check_root(&good).is_ok());
        assert_eq!(std::fs::read_dir(&good).expect("read").count(), 0);
    }

    #[test]
    fn a_link_to_a_whole_drive_is_refused() {
        let temp = TempDir::new().expect("tempdir");
        let locations = WorktreeLocations::new(LiveConfig::default(), temp.path().join("state"));
        let drive = temp.path().ancestors().last().expect("drive");
        let link = temp.path().join("link");
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([&link, drive])
                .output()
                .expect("mklink /J");
            assert!(made.status.success(), "mklink /J failed");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(drive, &link).expect("symlink");
        let err = locations.check_root(&link).expect_err("refused");
        assert!(err.contains("whole drive"), "{err}");
    }

    #[test]
    fn agent_files_above_a_root_only_are_refused() {
        let temp = TempDir::new().expect("tempdir");
        let workspace = temp.path().join("projects").join("repo");
        let root = temp.path().join("elsewhere").join("root");
        for dir in [&workspace, &root] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        // Above both, so already part of what the user trusted.
        std::fs::write(temp.path().join(".mcp.json"), "{}").expect("write");
        assert_eq!(check_parents(&root, &workspace), Ok(()));
        std::fs::write(temp.path().join("elsewhere").join(".mcp.json"), "{}").expect("write");
        let err = check_parents(&root, &workspace).expect_err("refused");
        assert!(err.contains(".mcp.json"), "{err}");
    }
}
