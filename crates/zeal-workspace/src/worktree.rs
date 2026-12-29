//! Smart Git worktree lifecycle isolated under `<repo_root>/.zeal/worktrees/`.

use crate::WorkspaceError;
use crate::diff::is_link;
use crate::git::GitBinary;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const MAX_IDENT_LEN: usize = 48;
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

/// Manages isolated Git worktrees stored under `<repo_root>/.zeal/worktrees/<id>`
/// on dedicated `zeal/<session_short>/<id>` branches.
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    git: GitBinary,
    repo_root: PathBuf,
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
        })
    }

    /// Returns the resolved repository root path.
    #[must_use]
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Returns the `<repo_root>/.zeal/worktrees` directory path.
    #[must_use]
    pub fn worktrees_dir(&self) -> PathBuf {
        self.repo_root.join(".zeal").join("worktrees")
    }

    /// Creates a new worktree at `<repo_root>/.zeal/worktrees/<id>` on branch
    /// `zeal/<session_short>/<id>` branching from `HEAD`.
    pub fn create(&self, session_short: &str, id: &str) -> Result<WorktreeInfo, WorkspaceError> {
        validate_ident(session_short, "session_short")?;
        validate_ident(id, "worktree id")?;

        let base_out = self
            .git
            .run_in_repo(&self.repo_root, ["rev-parse", "HEAD"])?;
        let base_oid = String::from_utf8_lossy(&base_out).trim().to_string();
        if base_oid.is_empty() {
            return Err(WorkspaceError::Git {
                command: "rev-parse".to_string(),
                detail: "HEAD resolved to an empty commit OID".to_string(),
            });
        }

        // A repository can contain links, also as `.zeal`. Agents would then work at a place
        // that the repository chose.
        crate::diff::check_no_symlink_inside(&self.repo_root, ".zeal/worktrees")?;
        let worktrees_dir = self.worktrees_dir();
        std::fs::create_dir_all(&worktrees_dir)
            .map_err(|err| WorkspaceError::io(&worktrees_dir, err))?;

        let target_path = worktrees_dir.join(id);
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
            if let Err(cleanup) = self.remove(id, true) {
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

    /// Lists active Zeal-managed worktrees under `<repo_root>/.zeal/worktrees/`.
    pub fn list(&self) -> Result<Vec<WorktreeInfo>, WorkspaceError> {
        let out = self
            .git
            .run_in_repo(&self.repo_root, ["worktree", "list", "--porcelain"])?;
        let text = String::from_utf8_lossy(&out);
        let managed_prefix = normalize_compare_key(&self.worktrees_dir());
        let mut results = Vec::new();

        for entry in parse_porcelain(&text) {
            if entry.prunable {
                continue;
            }
            let norm = normalize_path(&entry.path);
            let key = normalize_compare_key(&norm);
            let prefix_with_sep = format!("{managed_prefix}/");
            let Some(rest) = key.strip_prefix(&prefix_with_sep) else {
                continue;
            };
            if rest.is_empty() || rest.contains('/') {
                continue;
            }
            let id = norm
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| rest.to_string());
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

    /// Removes the managed worktree `id` and deletes its `zeal/...` branch.
    pub fn remove(&self, id: &str, force: bool) -> Result<(), WorkspaceError> {
        validate_ident(id, "worktree id")?;
        let out = self
            .git
            .run_in_repo(&self.repo_root, ["worktree", "list", "--porcelain"])?;
        let text = String::from_utf8_lossy(&out);
        let managed_prefix = normalize_compare_key(&self.worktrees_dir());
        let prefix_with_sep = format!("{managed_prefix}/");
        let existing = parse_porcelain(&text).into_iter().find(|entry| {
            let norm = normalize_path(&entry.path);
            let key = normalize_compare_key(&norm);
            key.strip_prefix(&prefix_with_sep).is_some_and(|rest| {
                !rest.is_empty() && !rest.contains('/') && {
                    let entry_id = norm
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| rest.to_string());
                    entry_id == id
                }
            })
        });

        let target_path = existing.as_ref().map_or_else(
            || self.worktrees_dir().join(id),
            |w| normalize_path(&w.path),
        );
        let branch = existing.as_ref().map(|w| {
            w.branch
                .strip_prefix("refs/heads/")
                .unwrap_or(&w.branch)
                .to_string()
        });
        // No `git worktree prune` here: it also forgets other worktrees whose folder is gone,
        // and with them commits that are on no branch.
        let is_gone = existing.is_none() && !target_path.exists();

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
    /// It is kept if it is not a plain folder below [`Self::worktrees_dir`], if it holds
    /// files that are not committed (also ignored ones), or if it or its branch has commits
    /// that `HEAD` of the main checkout does not contain.
    pub fn remove_if_clean(
        &self,
        id: &str,
        path: &Path,
        branch: &str,
    ) -> Result<CleanRemoval, WorkspaceError> {
        validate_ident(id, "worktree id")?;
        let kept = |reason: &str| Ok(CleanRemoval::Kept(reason.to_string()));
        let target = self.worktrees_dir().join(id);
        let key = normalize_compare_key(&normalize_path(&target));
        if normalize_compare_key(&normalize_path(path)) != key {
            return kept("it is not in the worktree folder of this workspace");
        }

        let mut exists = true;
        for dir in [
            &self.repo_root.join(".zeal"),
            &self.worktrees_dir(),
            &target,
        ] {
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
        self.remove(id, false)?;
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

struct PorcelainEntry {
    path: PathBuf,
    head: String,
    branch: String,
    prunable: bool,
}

fn parse_porcelain(text: &str) -> Vec<PorcelainEntry> {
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
