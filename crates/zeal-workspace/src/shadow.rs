//! Snapshot and restore of a workspace through a shadow Git repository.

use crate::WorkspaceError;
use crate::filter::{is_builtin_secret, matches_protected_glob};
use crate::git::{GitBinary, ShadowGit};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use uuid::Uuid;

/// Most files one snapshot may add or update.
const MAX_CHANGED_FILES: usize = 50_000;
/// Most bytes one snapshot may add or update.
const MAX_CHANGED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Age after which temporary files of a crashed process are removed.
const STALE_TEMP_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Dependency and build directories left out unless a `.gitignore` re-includes them.
const DEFAULT_EXCLUDES: &str = "node_modules/\ntarget/\n.venv/\n__pycache__/\n.tox/\n\
                                .mypy_cache/\n.pytest_cache/\n.gradle/\n.DS_Store\n";

/// Store bytes exactly: no line-ending, filter, keyword, or encoding conversion.
/// `!working-tree-encoding` (unspecified) is required because git rejects the unset form.
const ATTRIBUTES: &str = "* -text -eol -filter -ident !working-tree-encoding\n";

/// Configuration of a [`ShadowRepo`].
#[derive(Debug, Clone)]
pub struct ShadowOptions {
    pub git: GitBinary,
    pub workspace_root: PathBuf,
    /// Directory owned by this workspace's shadow repository.
    pub shadow_dir: PathBuf,
    /// Files larger than this are not checkpointed.
    pub max_file_bytes: u64,
}

/// Why a file is not covered by a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    TooLarge,
    NestedRepository,
    /// Reached through a symlink or junction that may leave the workspace.
    Link,
    /// Locked, unreadable, or not a regular file.
    Unreadable,
}

/// A file the snapshot does not cover. Rewinding never touches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    pub path: String,
    pub reason: SkipReason,
}

/// A stored snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub commit_oid: String,
    pub tree_oid: String,
    pub skipped: Vec<SkippedFile>,
}

/// Outcome of [`ShadowRepo::restore`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub restored: Vec<String>,
    pub deleted: Vec<String>,
    /// Paths that differ in the target but were left alone because the safety
    /// snapshot does not cover their current content.
    pub skipped: Vec<String>,
}

struct State {
    /// Private index, so that several processes never contend for one `index.lock`.
    index: PathBuf,
    last: Option<(String, String)>,
}

/// Shadow repository of one workspace.
pub struct ShadowRepo {
    git: ShadowGit,
    root: PathBuf,
    shadow_dir: PathBuf,
    max_file_bytes: u64,
    state: Mutex<State>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirKind {
    Plain,
    Link,
    NestedRepository,
}

#[derive(Debug)]
struct Change {
    path: String,
    in_target: bool,
    in_safety: bool,
}

impl ShadowRepo {
    /// Opens (or creates) the shadow repository described by `options`.
    pub fn open(options: ShadowOptions) -> Result<Self, WorkspaceError> {
        let root = options.workspace_root;
        let shadow_dir = options.shadow_dir;
        if root.parent().is_none() {
            return Err(WorkspaceError::Unsupported(
                "it is the root of a drive".to_string(),
            ));
        }
        if shadow_dir.starts_with(&root) {
            return Err(WorkspaceError::Unsupported(
                "it contains the zeal state directory".to_string(),
            ));
        }

        let git_dir = shadow_dir.join("repo.git");
        for dir in [git_dir.join("info"), shadow_dir.join("tmp")] {
            fs::create_dir_all(&dir).map_err(|err| WorkspaceError::io(&dir, err))?;
        }
        remove_stale_temp_files(&shadow_dir.join("tmp"));
        let empty_file = shadow_dir.join("empty");
        for (path, content) in [
            (empty_file.clone(), ""),
            (git_dir.join("info").join("exclude"), DEFAULT_EXCLUDES),
            (git_dir.join("info").join("attributes"), ATTRIBUTES),
        ] {
            fs::write(&path, content).map_err(|err| WorkspaceError::io(&path, err))?;
        }

        let repo = Self {
            git: ShadowGit {
                git: options.git,
                git_dir,
                work_tree: root.clone(),
                empty_file,
            },
            state: Mutex::new(State {
                index: new_index_path(&shadow_dir),
                last: None,
            }),
            root,
            shadow_dir,
            max_file_bytes: options.max_file_bytes,
        };
        if !repo.git.git_dir.join("HEAD").exists() {
            let index = repo.lock_state().index.clone();
            repo.git.run(&index, ["init", "-q", "--template="], None)?;
        }
        Ok(repo)
    }

    /// Returns the directory holding the shadow repository.
    #[must_use]
    pub fn shadow_dir(&self) -> &Path {
        &self.shadow_dir
    }

    /// Records the current workspace files and returns the snapshot.
    ///
    /// `protected_globs` are user-configured patterns excluded in addition to the
    /// built-in credential rules.
    pub fn snapshot(
        &self,
        message: &str,
        protected_globs: &[String],
    ) -> Result<Snapshot, WorkspaceError> {
        let mut state = self.lock_state();
        match self.snapshot_locked(&mut state, message, protected_globs) {
            Ok(snapshot) => Ok(snapshot),
            Err(err @ (WorkspaceError::TooLarge(_) | WorkspaceError::Io { .. })) => Err(err),
            Err(first) => {
                // A corrupt index or a file that vanished mid-scan: rebuild once.
                tracing::debug!(error = %first, "retrying snapshot with a new index");
                self.reset_index(&mut state);
                self.snapshot_locked(&mut state, message, protected_globs)
            }
        }
    }

    fn snapshot_locked(
        &self,
        state: &mut State,
        message: &str,
        protected_globs: &[String],
    ) -> Result<Snapshot, WorkspaceError> {
        let index = state.index.clone();
        let listing = self.git.run(
            &index,
            self.list_args(&["-t", "--cached", "--others", "--modified"]),
            None,
        )?;

        let mut cached = Vec::new();
        let mut candidates = Vec::new();
        let mut skipped = Vec::new();
        for entry in listing.split(|b| *b == 0).filter(|e| e.len() > 2) {
            let (tag, raw) = (entry[0], &entry[2..]);
            let Ok(path) = std::str::from_utf8(raw) else {
                skipped.push(SkippedFile {
                    path: String::from_utf8_lossy(raw).into_owned(),
                    reason: SkipReason::Unreadable,
                });
                continue;
            };
            match tag {
                b'?' => candidates.push((path.to_string(), true)),
                b'C' => candidates.push((path.to_string(), false)),
                _ => cached.push(path.to_string()),
            }
        }

        let ignored = self
            .git
            .run(&index, self.list_args(&["--cached", "--ignored"]), None)?;
        let mut removals: HashSet<String> = split_paths(&ignored);
        removals.extend(
            cached
                .iter()
                .filter(|p| is_excluded(p, protected_globs))
                .cloned(),
        );
        if cfg!(windows) {
            // A case-only rename leaves the old spelling in the index, because the
            // filesystem still resolves it.
            let renamed: HashSet<String> = candidates
                .iter()
                .filter(|(_, untracked)| *untracked)
                .map(|(p, _)| p.to_lowercase())
                .collect();
            removals.extend(
                cached
                    .iter()
                    .filter(|p| renamed.contains(&p.to_lowercase()))
                    .cloned(),
            );
        }

        let mut dirs = HashMap::new();
        let mut additions = Vec::new();
        let mut total: u64 = 0;
        for (path, _) in candidates {
            if removals.contains(&path) || is_excluded(&path, protected_globs) {
                continue;
            }
            match self.classify(&path, &mut dirs) {
                Ok(size) => {
                    total = total.saturating_add(size);
                    additions.push(path);
                }
                Err(reason) => {
                    if reason != SkipReason::Unreadable {
                        // Do not keep an outdated copy that looks current.
                        removals.insert(path.clone());
                    }
                    skipped.push(SkippedFile { path, reason });
                }
            }
        }
        if additions.len() > MAX_CHANGED_FILES || total > MAX_CHANGED_BYTES {
            return Err(WorkspaceError::TooLarge(format!(
                "{} changed files, {} MiB; add build output to .gitignore or .zealignore",
                additions.len(),
                total / (1024 * 1024)
            )));
        }

        if !removals.is_empty() {
            self.git.run(
                &index,
                ["update-index", "-z", "--force-remove", "--stdin"],
                Some(join_paths(removals.iter())),
            )?;
        }
        if !additions.is_empty() {
            self.git.run(
                &index,
                [
                    "update-index",
                    "-z",
                    "--add",
                    "--remove",
                    "--replace",
                    "--stdin",
                ],
                Some(join_paths(additions.iter())),
            )?;
        }

        let tree_oid = self.oid(&index, &["write-tree"])?;
        let commit_oid = match &state.last {
            Some((tree, commit)) if *tree == tree_oid => commit.clone(),
            _ => {
                let commit = self.oid(&index, &["commit-tree", &tree_oid, "-m", message])?;
                let reference = format!("refs/zeal/checkpoints/{commit}");
                self.git
                    .run(&index, ["update-ref", &reference, &commit], None)?;
                commit
            }
        };
        state.last = Some((tree_oid.clone(), commit_oid.clone()));
        Ok(Snapshot {
            commit_oid,
            tree_oid,
            skipped,
        })
    }

    /// Makes the workspace match `target_commit`, given the `safety` snapshot that
    /// was just taken of the current files.
    ///
    /// Only files whose current content is in `safety` are changed, so every change
    /// can be undone. If any write fails, all files are put back.
    pub fn restore(
        &self,
        safety: &Snapshot,
        target_commit: &str,
        protected_globs: &[String],
    ) -> Result<RestoreReport, WorkspaceError> {
        let state = self.lock_state();
        let index = state.index.clone();
        let changes = self.diff(&index, &safety.commit_oid, target_commit)?;
        let deleted: HashSet<String> = changes
            .iter()
            .filter(|c| !c.in_target)
            .map(|c| fold_case(&c.path))
            .collect();
        let uncovered: HashSet<&str> = safety.skipped.iter().map(|s| s.path.as_str()).collect();

        let mut report = RestoreReport::default();
        // Touched files whose current content can be put back from `safety`.
        let mut covered = Vec::new();
        let mut dirs = HashMap::new();
        for change in changes {
            let blocked = is_excluded(&change.path, protected_globs)
                || uncovered.contains(change.path.as_str())
                || !self.is_replaceable(&change, &deleted, &mut dirs);
            if blocked {
                report.skipped.push(change.path);
                continue;
            }
            if change.in_safety {
                covered.push(change.path.clone());
            }
            if change.in_target {
                report.restored.push(change.path);
            } else {
                report.deleted.push(change.path);
            }
        }
        if report.restored.is_empty() && report.deleted.is_empty() {
            return Ok(report);
        }

        // Materialize both versions first: running out of disk space or a damaged
        // repository is discovered before any workspace file is touched.
        let stage = self.shadow_dir.join("tmp").join(Uuid::new_v4().to_string());
        let result = self.restore_staged(&index, safety, target_commit, &stage, &report, &covered);
        let _ = fs::remove_dir_all(&stage);
        result.map(|()| report)
    }

    fn restore_staged(
        &self,
        index: &Path,
        safety: &Snapshot,
        target_commit: &str,
        stage: &Path,
        plan: &RestoreReport,
        covered: &[String],
    ) -> Result<(), WorkspaceError> {
        let new_files = stage.join("new");
        let old_files = stage.join("old");
        self.materialize(target_commit, &plan.restored, &new_files)?;
        self.materialize(&safety.commit_oid, covered, &old_files)?;

        let locked: Vec<String> = covered
            .iter()
            .filter(|p| is_locked(&self.root.join(p)))
            .cloned()
            .collect();
        if !locked.is_empty() {
            return Err(WorkspaceError::Locked(locked));
        }
        let modified = split_paths(
            &self
                .git
                .run(index, ["ls-files", "-z", "--modified"], None)?,
        );
        let changed: Vec<String> = covered
            .iter()
            .filter(|p| modified.contains(p.as_str()))
            .cloned()
            .collect();
        if !changed.is_empty() {
            return Err(WorkspaceError::ChangedDuringRestore(changed));
        }
        self.apply(plan, covered, &new_files, &old_files)
    }

    /// Changes the workspace files. On failure puts back every `covered` file from
    /// `old_files` and removes files that did not exist before.
    fn apply(
        &self,
        plan: &RestoreReport,
        covered: &[String],
        new_files: &Path,
        old_files: &Path,
    ) -> Result<(), WorkspaceError> {
        let mut failure = None;
        for path in &plan.deleted {
            if let Err(err) = remove_file(&self.root.join(path)) {
                failure = Some((path.clone(), err));
                break;
            }
        }
        if failure.is_none() {
            for path in &plan.deleted {
                self.remove_empty_parents(path);
            }
            for path in &plan.restored {
                if let Err(err) = put_file(&new_files.join(path), &self.root.join(path)) {
                    failure = Some((path.clone(), err));
                    break;
                }
            }
        }

        let Some((path, err)) = failure else {
            return Ok(());
        };
        let mut rolled_back = true;
        for path in plan.restored.iter().filter(|p| !covered.contains(p)) {
            let file = self.root.join(path);
            rolled_back &= !file.is_file() || remove_file(&file).is_ok();
        }
        for old in covered {
            rolled_back &= put_file(&old_files.join(old), &self.root.join(old)).is_ok();
        }
        Err(WorkspaceError::RestoreFailed {
            path,
            detail: err.to_string(),
            rolled_back,
        })
    }

    /// Writes `paths` as stored in `commit` below `dest`, outside the workspace.
    fn materialize(
        &self,
        commit: &str,
        paths: &[String],
        dest: &Path,
    ) -> Result<(), WorkspaceError> {
        fs::create_dir_all(dest).map_err(|err| WorkspaceError::io(dest, err))?;
        if paths.is_empty() {
            return Ok(());
        }
        let index = dest.with_extension("index");
        self.git.run(&index, ["read-tree", commit], None)?;
        let mut prefix = OsString::from("--prefix=");
        prefix.push(dest);
        prefix.push("/");
        self.git.run(
            &index,
            [
                OsString::from("checkout-index"),
                "-f".into(),
                "-z".into(),
                "--stdin".into(),
                prefix,
            ],
            Some(join_paths(paths.iter())),
        )?;
        Ok(())
    }

    fn diff(&self, index: &Path, from: &str, to: &str) -> Result<Vec<Change>, WorkspaceError> {
        let raw = self.git.run(
            index,
            ["diff-tree", "-r", "-z", "--no-renames", "--raw", from, to],
            None,
        )?;
        let mut fields = raw.split(|b| *b == 0).filter(|f| !f.is_empty());
        let mut changes = Vec::new();
        while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
            let path = String::from_utf8_lossy(path).into_owned();
            if !is_plain_relative(&path) {
                return Err(WorkspaceError::Git {
                    command: "diff-tree".to_string(),
                    detail: format!("unsafe path in checkpoint: {path:?}"),
                });
            }
            let status = meta.last().copied();
            changes.push(Change {
                path,
                in_target: status != Some(b'D'),
                in_safety: status != Some(b'A'),
            });
        }
        Ok(changes)
    }

    /// Checks that applying `change` cannot destroy content missing from the safety snapshot.
    fn is_replaceable(
        &self,
        change: &Change,
        deleted: &HashSet<String>,
        dirs: &mut HashMap<String, DirKind>,
    ) -> bool {
        // Every existing ancestor must be a plain directory, or a file being deleted.
        for (pos, _) in change.path.match_indices('/') {
            let parent = &change.path[..pos];
            match fs::symlink_metadata(self.root.join(parent)) {
                Ok(meta) if meta.is_dir() => {
                    if self.dir_kind(parent, dirs) != DirKind::Plain {
                        return false;
                    }
                }
                Ok(_) => return deleted.contains(&fold_case(parent)),
                Err(_) => break,
            }
        }
        match fs::symlink_metadata(self.root.join(&change.path)) {
            Err(err) => err.kind() == ErrorKind::NotFound,
            Ok(meta) if meta.is_dir() => {
                !change.in_safety
                    && !is_link(&meta)
                    && self.contains_only_deleted(&change.path, deleted)
            }
            Ok(_) => change.in_safety || deleted.contains(&fold_case(&change.path)),
        }
    }

    fn contains_only_deleted(&self, rel: &str, deleted: &HashSet<String>) -> bool {
        let Ok(entries) = fs::read_dir(self.root.join(rel)) else {
            return false;
        };
        entries.into_iter().all(|entry| {
            let Ok(entry) = entry else { return false };
            let Ok(name) = entry.file_name().into_string() else {
                return false;
            };
            let child = format!("{rel}/{name}");
            match entry.metadata() {
                Ok(meta) if meta.is_dir() && !is_link(&meta) => {
                    self.contains_only_deleted(&child, deleted)
                }
                Ok(_) => deleted.contains(&fold_case(&child)),
                Err(_) => false,
            }
        })
    }

    /// Returns the size of a checkpointable file, or why it must be skipped.
    fn classify(&self, rel: &str, dirs: &mut HashMap<String, DirKind>) -> Result<u64, SkipReason> {
        // `ls-files` reports a repository inside the workspace as `name/`.
        if rel.ends_with('/') {
            return Err(SkipReason::NestedRepository);
        }
        if !is_plain_relative(rel) {
            return Err(SkipReason::Unreadable);
        }
        for (pos, _) in rel.match_indices('/') {
            match self.dir_kind(&rel[..pos], dirs) {
                DirKind::Plain => {}
                DirKind::Link => return Err(SkipReason::Link),
                DirKind::NestedRepository => return Err(SkipReason::NestedRepository),
            }
        }
        let path = self.root.join(rel);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            // Deleted files are recorded as deletions by `update-index --remove`.
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(0),
            Err(_) => return Err(SkipReason::Unreadable),
        };
        if is_link(&meta) {
            // Unix symlinks are stored as links; on Windows git would store the target.
            return if cfg!(unix) {
                Ok(0)
            } else {
                Err(SkipReason::Link)
            };
        }
        if meta.is_dir() {
            // A tracked file was replaced by a directory.
            return Ok(0);
        }
        if !meta.is_file() {
            return Err(SkipReason::Unreadable);
        }
        if meta.len() > self.max_file_bytes {
            return Err(SkipReason::TooLarge);
        }
        fs::File::open(&path)
            .map(|_| meta.len())
            .map_err(|_| SkipReason::Unreadable)
    }

    fn dir_kind(&self, rel: &str, cache: &mut HashMap<String, DirKind>) -> DirKind {
        if let Some(kind) = cache.get(rel) {
            return *kind;
        }
        let path = self.root.join(rel);
        let kind = if fs::symlink_metadata(&path).is_ok_and(|meta| is_link(&meta)) {
            DirKind::Link
        } else if fs::symlink_metadata(path.join(".git")).is_ok() {
            DirKind::NestedRepository
        } else {
            DirKind::Plain
        };
        cache.insert(rel.to_string(), kind);
        kind
    }

    fn remove_empty_parents(&self, rel: &str) {
        let mut parent = Path::new(rel).parent();
        while let Some(dir) = parent.filter(|p| !p.as_os_str().is_empty()) {
            // `remove_dir` refuses non-empty directories.
            if fs::remove_dir(self.root.join(dir)).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }

    fn list_args(&self, modes: &[&str]) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["ls-files".into(), "-z".into()];
        args.extend(modes.iter().map(OsString::from));
        args.push("--exclude-standard".into());
        let zealignore = self.root.join(".zealignore");
        if zealignore.is_file() {
            args.push("--exclude-from".into());
            args.push(zealignore.into());
        }
        args
    }

    fn oid(&self, index: &Path, args: &[&str]) -> Result<String, WorkspaceError> {
        let out = self.git.run(index, args, None)?;
        let oid = String::from_utf8_lossy(&out).trim().to_string();
        if oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(oid)
        } else {
            Err(WorkspaceError::Git {
                command: args.first().copied().unwrap_or_default().to_string(),
                detail: format!("unexpected object id {oid:?}"),
            })
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        // The state is only an index path and a cache, so it is valid after a panic.
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn reset_index(&self, state: &mut State) {
        remove_index(&state.index);
        state.index = new_index_path(&self.shadow_dir);
        state.last = None;
    }
}

impl Drop for ShadowRepo {
    fn drop(&mut self) {
        let index = self.lock_state().index.clone();
        remove_index(&index);
    }
}

fn new_index_path(shadow_dir: &Path) -> PathBuf {
    shadow_dir
        .join("tmp")
        .join(format!("index-{}", Uuid::new_v4()))
}

fn remove_stale_temp_files(tmp: &Path) {
    let Ok(entries) = fs::read_dir(tmp) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age > STALE_TEMP_AGE));
        if stale {
            let _ = fs::remove_dir_all(entry.path());
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn remove_index(index: &Path) {
    let _ = fs::remove_file(index);
    let _ = fs::remove_file(index.with_extension("lock"));
}

fn is_excluded(rel: &str, protected_globs: &[String]) -> bool {
    is_builtin_secret(rel)
        || protected_globs
            .iter()
            .any(|g| matches_protected_glob(g, rel))
}

fn split_paths(raw: &[u8]) -> HashSet<String> {
    raw.split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .filter_map(|p| String::from_utf8(p.to_vec()).ok())
        .collect()
}

fn join_paths<'a>(paths: impl Iterator<Item = &'a String>) -> Vec<u8> {
    let mut out = Vec::new();
    for path in paths {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
    }
    out
}

fn is_plain_relative(rel: &str) -> bool {
    !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn fold_case(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

#[cfg(windows)]
fn is_link(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    // Junctions are reparse points but not symlinks, and git descends into them.
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(windows)]
fn is_locked(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const FILE_WRITE_DATA: u32 = 0x0002;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let read_only = fs::metadata(path).is_ok_and(|m| m.permissions().readonly());
    let access = if read_only {
        DELETE
    } else {
        DELETE | FILE_WRITE_DATA
    };
    fs::OpenOptions::new()
        .access_mode(access)
        .open(path)
        .is_err_and(|err| err.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

#[cfg(not(windows))]
fn is_locked(_path: &Path) -> bool {
    false
}

#[cfg(windows)]
fn clear_read_only(path: &Path) {
    if let Ok(meta) = fs::metadata(path)
        && meta.permissions().readonly()
    {
        let mut permissions = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = fs::set_permissions(path, permissions);
    }
}

#[cfg(not(windows))]
fn clear_read_only(_path: &Path) {}

/// Removes a file, retrying briefly because Windows virus scanners and indexers
/// hold newly written files open for a moment.
fn remove_file(path: &Path) -> std::io::Result<()> {
    clear_read_only(path);
    let mut attempt = 0;
    loop {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(_) if cfg!(windows) && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(err),
        }
    }
}

fn put_file(staged: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let staged_meta = fs::symlink_metadata(staged)?;
    if fs::symlink_metadata(dest).is_ok_and(|meta| is_link(&meta)) || is_link(&staged_meta) {
        // Never write through a link.
        remove_file(dest)?;
    }
    #[cfg(unix)]
    if is_link(&staged_meta) {
        return std::os::unix::fs::symlink(fs::read_link(staged)?, dest);
    }
    if fs::symlink_metadata(dest).is_ok_and(|meta| meta.is_dir()) {
        fs::remove_dir(dest)?;
    }
    clear_read_only(dest);
    fs::copy(staged, dest).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find_git;

    #[test]
    fn a_failed_write_puts_every_file_back() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().join("ws");
        let (new_files, old_files) = (dir.path().join("new"), dir.path().join("old"));
        for path in [&root, &new_files, &old_files] {
            fs::create_dir_all(path).expect("mkdir");
        }
        let repo = ShadowRepo::open(ShadowOptions {
            git: find_git(None, &root).expect("git"),
            workspace_root: root.clone(),
            shadow_dir: dir.path().join("shadow"),
            max_file_bytes: 1024,
        })
        .expect("open");
        for name in ["edited.txt", "deleted.txt"] {
            fs::write(root.join(name), "current").expect("write");
            fs::write(old_files.join(name), "current").expect("write");
        }
        fs::write(new_files.join("edited.txt"), "target").expect("write");
        fs::write(new_files.join("created.txt"), "target").expect("write");
        // "missing.txt" was never staged, so writing it fails last.
        let plan = RestoreReport {
            restored: ["edited.txt", "created.txt", "missing.txt"]
                .map(String::from)
                .to_vec(),
            deleted: vec!["deleted.txt".to_string()],
            skipped: Vec::new(),
        };
        let covered = ["edited.txt", "deleted.txt"].map(String::from);

        match repo.apply(&plan, &covered, &new_files, &old_files) {
            Err(WorkspaceError::RestoreFailed {
                path, rolled_back, ..
            }) => {
                assert_eq!(path, "missing.txt");
                assert!(rolled_back);
            }
            other => panic!("expected RestoreFailed, got {other:?}"),
        }
        for name in ["edited.txt", "deleted.txt"] {
            assert_eq!(fs::read(root.join(name)).expect("read"), b"current");
        }
        assert!(!root.join("created.txt").exists());
    }
}
