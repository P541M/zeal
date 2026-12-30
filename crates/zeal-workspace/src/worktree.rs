//! Smart Git worktree lifecycle. Worktrees live under `<repo_root>/.zeal/worktrees/`, or in a
//! folder per repository below a root that the user chose.

use crate::WorkspaceError;
use crate::diff::is_link;
use crate::git::GitBinary;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const MAX_IDENT_LEN: usize = 48;
/// Longest part of a repository name in the name of its folder below a custom root.
const MAX_REPO_NAME_LEN: usize = 24;
const LOCK_RETRY_BACKOFFS: [Duration; 3] = [
    Duration::from_millis(50),
    Duration::from_millis(150),
    Duration::from_millis(300),
];

/// Metadata for a Zeal-managed Git worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub id: String,
    pub path: PathBuf,
    pub branch: String,
    pub base_oid: String,
}

/// Manages isolated Git worktrees on dedicated `zeal/<session_short>/<id>` branches.
///
/// New worktrees go to [`Self::worktrees_dir`]. Removal works from the recorded path of a
/// worktree, so it also reaches those made before the root changed.
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    git: GitBinary,
    repo_root: PathBuf,
    /// Folder for the worktrees of all repositories, instead of `<repo_root>/.zeal/worktrees`.
    root: Option<PathBuf>,
}

/// Result of [`WorktreeManager::remove_if_clean`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanRemoval {
    /// The worktree and its branch were deleted.
    Removed,
    /// There was no folder and no registration left to delete.
    Gone,
    /// Nothing was deleted, for the reason given.
    Kept(String),
}

impl WorktreeManager {
    /// Constructs a [`WorktreeManager`] after verifying `repo_root` is inside a Git repository.
    pub fn new(git: GitBinary, repo_root: PathBuf) -> Result<Self, WorkspaceError> {
        let out = git.run_in_repo(&repo_root, ["rev-parse", "--show-toplevel"])?;
        let top = String::from_utf8_lossy(&out).trim().to_string();
        if top.is_empty() {
            return Err(WorkspaceError::Unsupported(format!(
                "'{}' is not inside a Git repository",
                repo_root.display()
            )));
        }
        Ok(Self {
            git,
            repo_root: normalize_path(&PathBuf::from(top)),
            root: None,
        })
    }

    /// Returns the resolved repository root path.
    #[must_use]
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Puts new worktrees into a folder for this repository below `root`, if given.
    #[must_use]
    pub fn with_root(mut self, root: Option<PathBuf>) -> Self {
        self.root = root;
        self
    }

    /// The folder that new worktrees are made in.
    #[must_use]
    pub fn worktrees_dir(&self) -> PathBuf {
        match &self.root {
            Some(root) => root.join(self.repo_folder_name()),
            None => self.default_worktrees_dir(),
        }
    }

    /// Returns the `<repo_root>/.zeal/worktrees` directory path.
    #[must_use]
    pub fn default_worktrees_dir(&self) -> PathBuf {
        self.repo_root.join(".zeal").join("worktrees")
    }

    /// The name of this repository's folder below a custom root. The hash keeps apart
    /// repositories with the same name.
    fn repo_folder_name(&self) -> String {
        let name: String = self
            .repo_root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .take(MAX_REPO_NAME_LEN)
            .collect();
        let hash = Sha256::digest(normalize_compare_key(&self.repo_root).as_bytes());
        let short: String = hash.iter().take(4).map(|b| format!("{b:02x}")).collect();
        format!("{name}-{short}")
    }

    /// Whether `path` is where this repository has, or had, worktree `id`.
    fn is_managed_path(&self, id: &str, path: &Path) -> bool {
        let (Some(name), Some(parent)) = (path.file_name(), path.parent()) else {
            return false;
        };
        let same = |a: &std::ffi::OsStr, b: &str| {
            let a = a.to_string_lossy();
            if cfg!(windows) {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        same(name, id)
            && (normalize_compare_key(parent)
                == normalize_compare_key(&self.default_worktrees_dir())
                || parent
                    .file_name()
                    .is_some_and(|name| same(name, &self.repo_folder_name())))
    }

    fn is_default_dir(&self, dir: &Path) -> bool {
        normalize_compare_key(dir) == normalize_compare_key(&self.default_worktrees_dir())
    }

    /// Whether the custom root that holds `path` can be looked at. A worktree of the default
    /// folder has no such root.
    fn root_is_there(&self, path: &Path) -> Result<bool, WorkspaceError> {
        let Some(parent) = path.parent().filter(|dir| !self.is_default_dir(dir)) else {
            return Ok(true);
        };
        let Some(root) = parent.parent() else {
            return Ok(false);
        };
        match std::fs::metadata(root) {
            Ok(meta) => Ok(meta.is_dir()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(WorkspaceError::io(root, err)),
        }
    }

    /// Creates a new worktree at `<worktrees_dir>/<id>` on branch `zeal/<session_short>/<id>`
    /// branching from `HEAD`. A custom root must exist and not lead through a link.
    pub fn create(&self, session_short: &str, id: &str) -> Result<WorktreeInfo, WorkspaceError> {
        self.create_from(session_short, id, None)
    }

    /// [`Self::create`] from the commit of the local branch `from` instead of `HEAD`.
    pub fn create_from(
        &self,
        session_short: &str,
        id: &str,
        from: Option<&str>,
    ) -> Result<WorktreeInfo, WorkspaceError> {
        validate_ident(session_short, "session_short")?;
        validate_ident(id, "worktree id")?;

        let base_out = match from {
            None => self
                .git
                .run_in_repo(&self.repo_root, ["rev-parse", "HEAD"])?,
            // `show-ref --verify` takes a full ref name only, never an expression.
            Some(branch) => self.git.run_in_repo(
                &self.repo_root,
                [
                    "show-ref",
                    "--verify",
                    "--hash",
                    &format!("refs/heads/{branch}"),
                ],
            )?,
        };
        let base_oid = String::from_utf8_lossy(&base_out).trim().to_string();
        if base_oid.is_empty() {
            return Err(WorkspaceError::Git {
                command: "rev-parse".to_string(),
                detail: "HEAD resolved to an empty commit OID".to_string(),
            });
        }

        let worktrees_dir = self.worktrees_dir();
        match &self.root {
            None => {
                // A repository can contain links, also as `.zeal`. Agents would then work at
                // a place that the repository chose.
                crate::diff::check_no_symlink_inside(&self.repo_root, ".zeal/worktrees")?;
                std::fs::create_dir_all(&worktrees_dir)
                    .map_err(|err| WorkspaceError::io(&worktrees_dir, err))?;
            }
            Some(root) => {
                if !root.is_dir() || leads_through_link(root) {
                    return Err(WorkspaceError::Unsupported(format!(
                        "the worktree folder {} is not a folder, or leads through a link",
                        root.display()
                    )));
                }
                match std::fs::create_dir(&worktrees_dir) {
                    Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => {
                        return Err(WorkspaceError::io(&worktrees_dir, err));
                    }
                    _ => {}
                }
                if !is_plain_dir(&worktrees_dir) {
                    return Err(WorkspaceError::Unsupported(format!(
                        "{} is a link",
                        worktrees_dir.display()
                    )));
                }
            }
        }

        let target_path = worktrees_dir.join(id);
        // Git accepts an empty folder that is already there.
        if std::fs::symlink_metadata(&target_path).is_ok() {
            return Err(WorkspaceError::Unsupported(format!(
                "{} already exists",
                target_path.display()
            )));
        }
        let branch = format!("zeal/{session_short}/{id}");
        self.git.run_in_repo(
            &self.repo_root,
            [
                "worktree",
                "add",
                "--no-checkout",
                "-b",
                branch.as_str(),
                &target_path.to_string_lossy(),
                base_oid.as_str(),
            ],
        )?;
        // A separate step, because settings can apply to the new worktree only.
        if let Err(err) = self.git.run_in_repo(
            &target_path,
            ["reset", "--hard", "--quiet", "--no-recurse-submodules"],
        ) {
            if let Err(cleanup) = self.remove(id, &normalize_path(&target_path), true) {
                tracing::warn!(id, error = %cleanup, "could not remove an incomplete worktree");
            }
            return Err(err);
        }

        Ok(WorktreeInfo {
            id: id.to_string(),
            path: normalize_path(&target_path),
            branch,
            base_oid,
        })
    }

    /// Lists the Zeal-managed worktrees of this repository, also those made with another root.
    pub fn list(&self) -> Result<Vec<WorktreeInfo>, WorkspaceError> {
        let out = self
            .git
            .run_in_repo(&self.repo_root, ["worktree", "list", "--porcelain"])?;
        let text = String::from_utf8_lossy(&out);
        let mut results = Vec::new();

        for entry in parse_porcelain(&text) {
            if entry.prunable {
                continue;
            }
            let norm = normalize_path(&entry.path);
            let Some(id) = norm.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if !self.is_managed_path(&id, &norm) {
                continue;
            }
            results.push(WorktreeInfo {
                id,
                path: norm,
                branch: entry
                    .branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&entry.branch)
                    .to_string(),
                base_oid: entry.head,
            });
        }
        Ok(results)
    }

    /// Removes the managed worktree `id` at `path` and deletes its `zeal/...` branch.
    ///
    /// `path` is the recorded path of the worktree, which need not be below the current root.
    pub fn remove(&self, id: &str, path: &Path, force: bool) -> Result<(), WorkspaceError> {
        validate_ident(id, "worktree id")?;
        let refused = |reason: &str| {
            Err(WorkspaceError::Unsupported(format!(
                "{} {reason}",
                path.display()
            )))
        };
        if !self.is_managed_path(id, path) {
            return refused("is not in a worktree folder of this repository");
        }
        // A folder on an unplugged drive still holds the worktree and its changes.
        let unavailable = "cannot be removed: its worktree folder is not available";
        if !self.root_is_there(path)? {
            return refused(unavailable);
        }
        // Removing through a link could delete files of another folder.
        let on_disk = is_present(path)?;
        if on_disk && leads_through_link(path) {
            return refused("leads through a link");
        }
        let out = self
            .git
            .run_in_repo(&self.repo_root, ["worktree", "list", "--porcelain"])?;
        let text = String::from_utf8_lossy(&out);
        let key = normalize_compare_key(&normalize_path(path));
        let existing = parse_porcelain(&text)
            .into_iter()
            .find(|entry| normalize_compare_key(&normalize_path(&entry.path)) == key);
        if existing.is_none() && on_disk {
            return refused("is not a worktree of this repository");
        }
        // A drive mounted on a folder can leave the root and take the folder below it.
        if existing.is_some()
            && let Some(parent) = path.parent().filter(|dir| !self.is_default_dir(dir))
            && !is_present(parent)?
        {
            return refused(unavailable);
        }

        let target_path = existing
            .as_ref()
            .map_or_else(|| path.to_path_buf(), |w| normalize_path(&w.path));
        let branch = existing.as_ref().map(|w| {
            w.branch
                .strip_prefix("refs/heads/")
                .unwrap_or(&w.branch)
                .to_string()
        });
        // No `git worktree prune` here: it also forgets other worktrees whose folder is gone,
        // and with them commits that are on no branch.
        let is_gone = existing.is_none() && !is_present(&target_path)?;

        if !(force && is_gone) {
            let mut last_err = None;
            for (attempt, backoff) in std::iter::once(Duration::ZERO)
                .chain(LOCK_RETRY_BACKOFFS)
                .enumerate()
            {
                if attempt > 0 {
                    std::thread::sleep(backoff);
                }
                let target_str = target_path.to_string_lossy().into_owned();
                let args: Vec<&str> = if force {
                    vec!["worktree", "remove", "--force", &target_str]
                } else {
                    vec!["worktree", "remove", &target_str]
                };
                // Without `--force`, git checks the files with the settings of the worktree.
                let checked = target_path.exists().then_some(target_path.as_path());
                match self.git.run_in_repo_and(&self.repo_root, checked, args) {
                    Ok(_) => {
                        last_err = None;
                        break;
                    }
                    Err(err) => {
                        let msg = err.to_string().to_ascii_lowercase();
                        let transient = cfg!(windows)
                            && (msg.contains("permission denied")
                                || msg.contains("being used by another process")
                                || msg.contains("unable to delete")
                                || msg.contains("device or resource busy"));
                        last_err = Some(err);
                        if !transient {
                            break;
                        }
                    }
                }
            }
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        // The folder of the repository below a custom root goes with its last worktree.
        // This fails while it holds anything.
        if let Some(parent) = path.parent()
            && !self.is_default_dir(parent)
        {
            let _ = std::fs::remove_dir(parent);
        }

        if let Some(branch_name) = branch
            && branch_name.starts_with("zeal/")
        {
            let flag = if force { "-D" } else { "-d" };
            if let Err(err) = self
                .git
                .run_in_repo(&self.repo_root, ["branch", flag, &branch_name])
            {
                if !force {
                    return Err(err);
                }
                tracing::warn!(branch = %branch_name, error = %err, "could not delete worktree branch");
            }
        }

        Ok(())
    }

    /// Removes worktree `id` at `path` with its branch `branch`, unless that could lose work.
    ///
    /// It is kept if it is not a plain folder in a worktree folder of this repository, if it
    /// holds files that are not committed (also ignored ones), or if it or its branch has commits
    /// that `HEAD` of the main checkout does not contain.
    pub fn remove_if_clean(
        &self,
        id: &str,
        path: &Path,
        branch: &str,
    ) -> Result<CleanRemoval, WorkspaceError> {
        validate_ident(id, "worktree id")?;
        let kept = |reason: &str| Ok(CleanRemoval::Kept(reason.to_string()));
        let target = path.to_path_buf();
        let key = normalize_compare_key(&normalize_path(&target));
        let Some(parent) = path.parent().filter(|_| self.is_managed_path(id, path)) else {
            return kept("it is not in the worktree folder of this workspace");
        };

        let is_default = self.is_default_dir(parent);
        let unavailable = "its worktree folder is not available";
        // A custom root on an unplugged drive still holds the worktree and its changes.
        if !self.root_is_there(path)? {
            return kept(unavailable);
        }
        let mut dirs = vec![parent.to_path_buf(), target.clone()];
        // In the repository, `.zeal` must not be a link either.
        if is_default {
            dirs.insert(0, self.repo_root.join(".zeal"));
        }
        let mut exists = true;
        for dir in &dirs {
            match std::fs::symlink_metadata(dir) {
                Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
                Ok(_) => return kept("its path leads through a link"),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    exists = false;
                    break;
                }
                Err(err) => return Err(WorkspaceError::io(dir, err)),
            }
        }
        if exists && leads_through_link(&target) {
            return kept("its path leads through a link");
        }

        let head = format!("refs/heads/{branch}^{{commit}}");
        let branch_oid = self
            .git
            .run_in_repo_optional(
                &self.repo_root,
                ["rev-parse", "--verify", "--quiet", head.as_str()],
            )?
            .map(|out| String::from_utf8_lossy(&out).trim().to_string());
        if let Some(oid) = &branch_oid
            && !self.is_merged(oid)?
        {
            return kept("its branch has commits that are not merged");
        }

        // Not `list`, which leaves out worktrees whose folder is gone.
        let out = self
            .git
            .run_in_repo(&self.repo_root, ["worktree", "list", "--porcelain"])?;
        let registered = parse_porcelain(&String::from_utf8_lossy(&out))
            .into_iter()
            .find(|entry| normalize_compare_key(&normalize_path(&entry.path)) == key);
        match (exists, registered) {
            (false, None) => return Ok(CleanRemoval::Gone),
            (true, None) => return kept("git does not know it as a worktree"),
            (false, Some(entry)) => {
                if !is_default && !is_present(parent)? {
                    return kept(unavailable);
                }
                // Commits without a branch are lost when git forgets the worktree.
                if !entry.head.is_empty() && !self.is_merged(&entry.head)? {
                    return kept("it has commits that are not merged");
                }
            }
            (true, Some(_)) => {
                let git = self.git.with_work_tree(target.clone());
                let out = git.run_in_repo(
                    &target,
                    [
                        "status",
                        "--porcelain",
                        "--ignored",
                        "--untracked-files=all",
                        "--ignore-submodules=none",
                    ],
                )?;
                let status = String::from_utf8_lossy(&out);
                if status.lines().any(|line| !line.starts_with("!!")) {
                    return kept("it has changes that are not committed");
                }
                if !status.is_empty() {
                    return kept("it has files that git ignores");
                }
                let out = git.run_in_repo(&target, ["rev-parse", "HEAD"])?;
                if !self.is_merged(String::from_utf8_lossy(&out).trim())? {
                    return kept("it has commits that are not merged");
                }
            }
        }
        self.remove(id, path, false)?;
        Ok(CleanRemoval::Removed)
    }

    /// Whether `HEAD` of the main checkout contains commit `oid`.
    fn is_merged(&self, oid: &str) -> Result<bool, WorkspaceError> {
        let found = self.git.run_in_repo_optional(
            &self.repo_root,
            ["merge-base", "--is-ancestor", oid, "HEAD"],
        )?;
        Ok(found.is_some())
    }
}

pub(crate) struct PorcelainEntry {
    pub(crate) path: PathBuf,
    head: String,
    pub(crate) branch: String,
    pub(crate) prunable: bool,
}

pub(crate) fn parse_porcelain(text: &str) -> Vec<PorcelainEntry> {
    let mut entries = Vec::new();
    let mut current: Option<PorcelainEntry> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(PorcelainEntry {
                path: PathBuf::from(path),
                head: String::new(),
                branch: String::new(),
                prunable: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                entry.head = head.to_string();
            } else if let Some(branch) = line.strip_prefix("branch ") {
                entry.branch = branch.to_string();
            } else if line.starts_with("prunable") {
                entry.prunable = true;
            }
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

fn validate_ident(value: &str, label: &str) -> Result<(), WorkspaceError> {
    if value.is_empty()
        || value.len() > MAX_IDENT_LEN
        || value.starts_with('-')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(WorkspaceError::Unsupported(format!(
            "invalid {label} '{value}': must match [a-zA-Z0-9_-]{{1,{MAX_IDENT_LEN}}} and not start with '-'"
        )));
    }
    Ok(())
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    PathBuf::from(stripped)
}

/// Whether the existing `path` is, or is below, a link or junction.
#[must_use]
pub fn leads_through_link(path: &Path) -> bool {
    normalize_compare_key(&normalize_path(path)) != normalize_compare_key(path)
}

/// Whether something is at `path`. Only "not found" counts as missing, so that a folder that
/// cannot be looked at is never taken for a deleted one.
fn is_present(path: &Path) -> Result<bool, WorkspaceError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(WorkspaceError::io(path, err)),
    }
}

fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
}

/// Resolves the directory inside `worktree_path` where a session rooted at
/// `session_workspace_root` (in `repo_root`) should execute.
///
/// When `session_workspace_root` is a subdirectory of `repo_root`, the same
/// relative suffix is joined onto `worktree_path` when it exists as a real
/// directory strictly inside `worktree_path`. Comparisons are normalized and
/// case-insensitive on Windows. Traversal (`..`), root/prefix segments, and
/// links that escape `worktree_path` fall back to `worktree_path`.
#[must_use]
pub fn resolve_worktree_execution_dir(
    session_workspace_root: &Path,
    repo_root: &Path,
    worktree_path: &Path,
) -> PathBuf {
    let norm_session = normalize_path(session_workspace_root);
    let norm_repo = normalize_path(repo_root);
    let norm_wt = normalize_path(worktree_path);

    let Some(rel) = relative_subdirectory(&norm_session, &norm_repo) else {
        return norm_wt;
    };
    if rel.as_os_str().is_empty() {
        return norm_wt;
    }

    let candidate = norm_wt.join(rel);
    if !candidate.is_dir() {
        return norm_wt;
    }
    let norm_candidate = normalize_path(&candidate);
    if relative_subdirectory(&norm_candidate, &norm_wt).is_some() {
        norm_candidate
    } else {
        norm_wt
    }
}

fn relative_subdirectory(path: &Path, base: &Path) -> Option<PathBuf> {
    let base_parts: Vec<String> = base
        .components()
        .map(component_compare_key)
        .collect::<Option<Vec<_>>>()?;
    let path_comps: Vec<Component<'_>> = path.components().collect();
    if path_comps.len() < base_parts.len() {
        return None;
    }
    for (base_key, path_comp) in base_parts.iter().zip(path_comps.iter()) {
        let path_key = component_compare_key(*path_comp)?;
        if *base_key != path_key {
            return None;
        }
    }
    let mut rel = PathBuf::new();
    for comp in &path_comps[base_parts.len()..] {
        match comp {
            Component::Normal(seg) => rel.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(rel)
}

fn component_compare_key(comp: Component<'_>) -> Option<String> {
    let raw = match comp {
        Component::Prefix(prefix) => prefix.as_os_str().to_string_lossy().into_owned(),
        Component::RootDir => "/".to_string(),
        Component::CurDir => return Some(".".to_string()),
        Component::ParentDir => return None,
        Component::Normal(seg) => seg.to_string_lossy().into_owned(),
    };
    Some(if cfg!(windows) {
        raw.to_lowercase()
    } else {
        raw
    })
}

fn normalize_compare_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}
