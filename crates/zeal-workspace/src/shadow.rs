//! Snapshot and restore of a workspace through a shadow Git repository.

use crate::WorkspaceError;
use crate::diff::{
    ReviewFile, ReviewFileKind, ReviewUnavailableReason, is_absent, is_excluded_diff_path,
};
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

/// Target checkpoint passed to [`ShadowRepo::restore`].
#[derive(Debug, Clone, Copy)]
pub struct RestoreTarget<'a> {
    pub commit_oid: &'a str,
    pub skipped_paths: &'a [String],
    pub protected_globs: &'a [String],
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

/// Summary of eligible file changes between a prior [`Snapshot`] and the current workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShadowDiffSummary {
    pub files: Vec<ReviewFile>,
    pub total_files: u32,
    pub total_added: u32,
    pub total_removed: u32,
    pub partial: bool,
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

struct RestoreCtx<'a> {
    index: &'a Path,
    safety: &'a Snapshot,
    target: &'a RestoreTarget<'a>,
    current_globs: &'a [String],
    stage: &'a Path,
}

impl ShadowRepo {
    /// Opens (or creates) the shadow repository described by `options`.
    pub fn open(options: ShadowOptions) -> Result<Self, WorkspaceError> {
        let root = options.workspace_root;
        let shadow_dir = options.shadow_dir;
        if root.parent().is_none() {
            return Err(WorkspaceError::Unsupported(
                "Checkpoints are disabled for a filesystem root. Open a dedicated project folder instead."
                    .to_string(),
            ));
        }
        if shadow_dir.starts_with(&root) {
            return Err(WorkspaceError::Unsupported(
                "Checkpoints are disabled because this folder contains Zeal's state directory. Open a dedicated project folder instead."
                    .to_string(),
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

    /// Computes the exact eligible file delta between `base` and the current workspace
    /// without creating a checkpoint commit or ref.
    pub fn diff_since_snapshot(
        &self,
        base: &Snapshot,
        protected_globs: &[String],
        max_files: usize,
    ) -> Result<ShadowDiffSummary, WorkspaceError> {
        let mut state = self.lock_state();
        let after_tree_oid = match self.refresh_tree_locked(&mut state, protected_globs) {
            Ok((tree_oid, _)) => tree_oid,
            Err(err @ (WorkspaceError::TooLarge(_) | WorkspaceError::Io { .. })) => {
                return Err(err);
            }
            Err(first) => {
                tracing::debug!(error = %first, "retrying diff_since_snapshot with a new index");
                self.reset_index(&mut state);
                self.refresh_tree_locked(&mut state, protected_globs)?.0
            }
        };
        if after_tree_oid == base.tree_oid {
            return Ok(ShadowDiffSummary::default());
        }
        let index = state.index.clone();
        self.diff_trees(
            &index,
            &base.tree_oid,
            &after_tree_oid,
            protected_globs,
            max_files,
        )
    }

    fn snapshot_locked(
        &self,
        state: &mut State,
        message: &str,
        protected_globs: &[String],
    ) -> Result<Snapshot, WorkspaceError> {
        let (tree_oid, skipped) = self.refresh_tree_locked(state, protected_globs)?;
        let index = state.index.clone();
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

    fn refresh_tree_locked(
        &self,
        state: &mut State,
        protected_globs: &[String],
    ) -> Result<(String, Vec<SkippedFile>), WorkspaceError> {
        let index = state.index.clone();
        let listing = self.git.run_ignore_case(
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

        let ignored =
            self.git
                .run_ignore_case(&index, self.list_args(&["--cached", "--ignored"]), None)?;
        let mut removals: HashSet<String> = split_paths(&ignored);
        removals.extend(
            cached
                .iter()
                .filter(|p| is_excluded(p, protected_globs))
                .cloned(),
        );
        if cfg!(windows) && !cached.is_empty() {
            // `core.ignorecase=true` hides case-only renames from `--others`. Check
            // case-sensitive untracked entries only against already-cached paths so
            // ignored files are never pulled in.
            let cached_by_lower: HashMap<String, Vec<String>> = {
                let mut map: HashMap<String, Vec<String>> = HashMap::new();
                for path in &cached {
                    if !removals.contains(path) {
                        map.entry(path.to_lowercase())
                            .or_default()
                            .push(path.clone());
                    }
                }
                map
            };
            let sensitive_others = self.git.run(&index, self.list_args(&["--others"]), None)?;
            for path in split_paths(&sensitive_others) {
                if let Some(old_spellings) = cached_by_lower.get(&path.to_lowercase())
                    && !old_spellings.contains(&path)
                {
                    removals.extend(old_spellings.iter().cloned());
                    if !candidates.iter().any(|(c, _)| c == &path) {
                        candidates.push((path, true));
                    }
                }
            }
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
        Ok((tree_oid, skipped))
    }

    fn diff_trees(
        &self,
        index: &Path,
        base_tree_oid: &str,
        after_tree_oid: &str,
        protected_globs: &[String],
        max_files: usize,
    ) -> Result<ShadowDiffSummary, WorkspaceError> {
        let name_status_raw = self.git.run(
            index,
            [
                "diff-tree",
                "-r",
                "-M",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                "--name-status",
                base_tree_oid,
                after_tree_oid,
            ],
            None,
        )?;
        let numstat_raw = self.git.run(
            index,
            [
                "diff-tree",
                "-r",
                "-M",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                "--numstat",
                base_tree_oid,
                after_tree_oid,
            ],
            None,
        )?;

        let stats = parse_diff_tree_numstat(&numstat_raw);
        let mut eligible = Vec::new();
        let mut fields = name_status_raw.split(|b| *b == 0);
        while let Some(status_bytes) = fields.next() {
            if status_bytes.is_empty() {
                continue;
            }
            let Ok(status) = std::str::from_utf8(status_bytes) else {
                continue;
            };
            let code = status.as_bytes()[0];
            let (kind, path, old_path) = match code {
                b'R' | b'C' => {
                    let Some(old_b) = fields.next() else {
                        break;
                    };
                    let Some(new_b) = fields.next() else {
                        break;
                    };
                    let (Ok(old_s), Ok(new_s)) =
                        (std::str::from_utf8(old_b), std::str::from_utf8(new_b))
                    else {
                        continue;
                    };
                    (
                        if code == b'R' {
                            ReviewFileKind::Renamed
                        } else {
                            ReviewFileKind::Added
                        },
                        new_s.to_string(),
                        Some(old_s.to_string()),
                    )
                }
                b'A' => {
                    let Some(p_b) = fields.next() else {
                        break;
                    };
                    let Ok(p_s) = std::str::from_utf8(p_b) else {
                        continue;
                    };
                    (ReviewFileKind::Added, p_s.to_string(), None)
                }
                b'D' => {
                    let Some(p_b) = fields.next() else {
                        break;
                    };
                    let Ok(p_s) = std::str::from_utf8(p_b) else {
                        continue;
                    };
                    (ReviewFileKind::Deleted, p_s.to_string(), None)
                }
                _ => {
                    let Some(p_b) = fields.next() else {
                        break;
                    };
                    let Ok(p_s) = std::str::from_utf8(p_b) else {
                        continue;
                    };
                    (ReviewFileKind::Modified, p_s.to_string(), None)
                }
            };

            if is_excluded(&path, protected_globs)
                || is_excluded_diff_path(&path)
                || old_path.as_deref().is_some_and(|old| {
                    is_excluded(old, protected_globs) || is_excluded_diff_path(old)
                })
            {
                continue;
            }

            let (added_lines, removed_lines, unavailable) = match stats.get(&path) {
                Some(NumStatEntry::Counts(add, rem)) => (Some(*add), Some(*rem), None),
                Some(NumStatEntry::Binary) => (None, None, Some(ReviewUnavailableReason::Binary)),
                None => (None, None, None),
            };

            eligible.push(ReviewFile {
                path,
                old_path,
                kind,
                untracked: false,
                index_only: false,
                added_lines,
                removed_lines,
                unavailable,
            });
        }

        eligible.sort_by(|a, b| a.path.cmp(&b.path));
        let total_files = u32::try_from(eligible.len()).unwrap_or(u32::MAX);
        let mut total_added: u32 = 0;
        let mut total_removed: u32 = 0;
        for file in &eligible {
            total_added = total_added.saturating_add(file.added_lines.unwrap_or(0));
            total_removed = total_removed.saturating_add(file.removed_lines.unwrap_or(0));
        }
        let partial = eligible.len() > max_files;
        eligible.truncate(max_files);

        Ok(ShadowDiffSummary {
            files: eligible,
            total_files,
            total_added,
            total_removed,
            partial,
        })
    }

    /// Makes the workspace match `target`, given the `safety` snapshot that
    /// was just taken of the current files.
    ///
    /// Only files whose current content is in `safety` are overwritten or deleted,
    /// and paths not covered by `target` are never deleted. If any write fails,
    /// every file this restore changed is put back.
    pub fn restore(
        &self,
        safety: &Snapshot,
        target: &RestoreTarget<'_>,
        current_globs: &[String],
    ) -> Result<RestoreReport, WorkspaceError> {
        self.restore_with_hook(safety, target, current_globs, || {})
    }

    fn restore_with_hook(
        &self,
        safety: &Snapshot,
        target: &RestoreTarget<'_>,
        current_globs: &[String],
        before_apply: impl FnOnce(),
    ) -> Result<RestoreReport, WorkspaceError> {
        let state = self.lock_state();
        let index = state.index.clone();
        let changes = self.diff(&index, &safety.commit_oid, target.commit_oid)?;
        let uncovered: HashSet<String> =
            safety.skipped.iter().map(|s| fold_case(&s.path)).collect();
        let target_skipped: HashSet<String> =
            target.skipped_paths.iter().map(|p| fold_case(p)).collect();

        let stage = self.shadow_dir.join("tmp").join(Uuid::new_v4().to_string());
        let ctx = RestoreCtx {
            index: &index,
            safety,
            target,
            current_globs,
            stage: &stage,
        };
        let result =
            self.restore_in_stage(&ctx, changes, &uncovered, &target_skipped, before_apply);
        let _ = fs::remove_dir_all(&stage);
        result
    }

    fn restore_in_stage(
        &self,
        ctx: &RestoreCtx<'_>,
        changes: Vec<Change>,
        uncovered: &HashSet<String>,
        target_skipped: &HashSet<String>,
        before_apply: impl FnOnce(),
    ) -> Result<RestoreReport, WorkspaceError> {
        let candidate_deletions: Vec<String> = changes
            .iter()
            .filter(|c| !c.in_target)
            .map(|c| c.path.clone())
            .collect();
        let target_ignored = if candidate_deletions.is_empty() {
            HashSet::new()
        } else {
            self.check_target_ignored(
                ctx.index,
                ctx.target.commit_oid,
                &candidate_deletions,
                ctx.stage,
            )?
        };

        // First decide which deletions are allowed so `is_replaceable` knows which
        // paths will actually be cleared.
        let mut allowed_deletions = HashSet::new();
        for change in changes.iter().filter(|c| !c.in_target) {
            let folded = fold_case(&change.path);
            let blocked = is_builtin_secret(&change.path)
                || matches_any_glob(ctx.target.protected_globs, &change.path)
                || matches_any_glob(ctx.current_globs, &change.path)
                || is_covered_by_skipped(target_skipped, &folded)
                || target_ignored.contains(&folded)
                || is_covered_by_skipped(uncovered, &folded);
            if !blocked {
                allowed_deletions.insert(folded);
            }
        }

        let mut report = RestoreReport::default();
        // Touched files whose current content can be put back from `safety`.
        let mut covered = Vec::new();
        let mut dirs = HashMap::new();
        for change in changes {
            let folded = fold_case(&change.path);
            let blocked = if !change.in_target {
                !allowed_deletions.contains(&folded)
                    || !self.is_replaceable(&change, &allowed_deletions, &mut dirs)
            } else if is_builtin_secret(&change.path)
                || is_covered_by_skipped(uncovered, &folded)
                || is_covered_by_skipped(target_skipped, &folded)
            {
                true
            } else if matches_any_glob(ctx.current_globs, &change.path) {
                // A target file that matches only a user glob may be created if absent
                // on disk (e.g. undoing a rewind), never overwritten.
                let absent_on_disk = matches!(
                    fs::symlink_metadata(self.root.join(&change.path)),
                    Err(err) if is_absent(&err)
                );
                change.in_safety
                    || !absent_on_disk
                    || !self.is_replaceable(&change, &allowed_deletions, &mut dirs)
            } else {
                !self.is_replaceable(&change, &allowed_deletions, &mut dirs)
            };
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
        self.restore_staged(ctx, &report, &covered, before_apply)?;
        Ok(report)
    }

    fn check_target_ignored(
        &self,
        index: &Path,
        target_commit: &str,
        paths: &[String],
        stage: &Path,
    ) -> Result<HashSet<String>, WorkspaceError> {
        let raw_tree = self.git.run(
            index,
            ["ls-tree", "-r", "-z", "--name-only", target_commit],
            None,
        )?;
        let ignore_files: Vec<String> = split_paths(&raw_tree)
            .into_iter()
            .filter(|p| is_ignore_file_name(p))
            .collect();
        let ignore_tree = stage.join("ignore-tree");
        self.materialize(target_commit, &ignore_files, &ignore_tree)?;

        // Strip any leading UTF-8 BOM from materialized `.gitignore` files as raw bytes
        // so non-UTF-8 comments (e.g. Latin-1) still work and read errors abort early.
        for rel in &ignore_files {
            if is_gitignore_name(rel) {
                let path = ignore_tree.join(rel);
                let bytes = fs::read(&path).map_err(|err| WorkspaceError::io(&path, err))?;
                if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                    fs::write(&path, stripped).map_err(|err| WorkspaceError::io(&path, err))?;
                }
            }
        }

        // At snapshot time `--exclude-from .zealignore` has higher precedence than
        // `info/exclude` (DEFAULT_EXCLUDES) and root `.gitignore`. Appending
        // `.zealignore` bytes onto `ignore_tree/.gitignore` reproduces that exact
        // precedence under `git check-ignore --no-index`.
        let zealignore = ignore_tree.join(".zealignore");
        if zealignore.is_file() {
            let extra =
                fs::read(&zealignore).map_err(|err| WorkspaceError::io(&zealignore, err))?;
            let extra = extra.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&extra);
            let root_gitignore = ignore_tree.join(".gitignore");
            let mut combined = if root_gitignore.is_file() {
                fs::read(&root_gitignore).map_err(|err| WorkspaceError::io(&root_gitignore, err))?
            } else {
                Vec::new()
            };
            if !combined.is_empty() && !combined.ends_with(b"\n") {
                combined.push(b'\n');
            }
            combined.extend_from_slice(extra);
            fs::write(&root_gitignore, &combined)
                .map_err(|err| WorkspaceError::io(&root_gitignore, err))?;
        }

        let ignored = self.git.check_ignore(
            index,
            &ignore_tree,
            &self.git.empty_file,
            join_paths(paths.iter()),
        )?;
        Ok(split_paths(&ignored)
            .into_iter()
            .map(|p| fold_case(&p))
            .collect())
    }

    fn restore_staged(
        &self,
        ctx: &RestoreCtx<'_>,
        plan: &RestoreReport,
        covered: &[String],
        before_apply: impl FnOnce(),
    ) -> Result<(), WorkspaceError> {
        let new_files = ctx.stage.join("new");
        let old_files = ctx.stage.join("old");
        self.materialize(ctx.target.commit_oid, &plan.restored, &new_files)?;
        self.materialize(&ctx.safety.commit_oid, covered, &old_files)?;

        let locked: Vec<String> = covered
            .iter()
            .filter(|p| is_locked(&self.root.join(p)))
            .cloned()
            .collect();
        if !locked.is_empty() {
            return Err(WorkspaceError::Locked(locked));
        }
        let modified = split_paths(&self.git.run(
            ctx.index,
            ["ls-files", "-z", "--modified"],
            None,
        )?);
        let changed: Vec<String> = covered
            .iter()
            .filter(|p| modified.contains(p.as_str()))
            .cloned()
            .collect();
        if !changed.is_empty() {
            return Err(WorkspaceError::ChangedDuringRestore(changed));
        }
        before_apply();
        self.apply_with_write_hook(
            plan,
            covered,
            &new_files,
            &old_files,
            &ctx.safety.commit_oid,
            |_| Ok(()),
        )
    }

    /// Changes the workspace files. Files new to the workspace are created with
    /// `create_new` semantics so a file that appeared meanwhile is never overwritten.
    /// Each path is recorded BEFORE it is touched so a mid-copy failure always puts
    /// that path back too.
    #[cfg(test)]
    fn apply(
        &self,
        plan: &RestoreReport,
        covered: &[String],
        new_files: &Path,
        old_files: &Path,
    ) -> Result<(), WorkspaceError> {
        self.apply_with_write_hook(plan, covered, new_files, old_files, "safety", |_| Ok(()))
    }

    fn apply_with_write_hook(
        &self,
        plan: &RestoreReport,
        covered: &[String],
        new_files: &Path,
        old_files: &Path,
        safety_commit: &str,
        mut on_write: impl FnMut(&str) -> std::io::Result<()>,
    ) -> Result<(), WorkspaceError> {
        let covered_set: HashSet<&str> = covered.iter().map(String::as_str).collect();
        let mut touched_deletions = Vec::new();
        let mut touched_overwrites = Vec::new();
        let mut actually_created = Vec::new();
        let mut already_exists = None;
        let mut failure = None;

        for path in &plan.deleted {
            touched_deletions.push(path.clone());
            if let Err(err) = remove_file(&self.root.join(path)) {
                failure = Some((path.clone(), err));
                break;
            }
        }
        if failure.is_none() {
            for path in &touched_deletions {
                self.remove_empty_parents(path);
            }
            for path in &plan.restored {
                let staged = new_files.join(path);
                let dest = self.root.join(path);
                if covered_set.contains(path.as_str()) {
                    touched_overwrites.push(path.clone());
                    if let Err(err) = on_write(path).and_then(|()| put_file(&staged, &dest)) {
                        failure = Some((path.clone(), err));
                        break;
                    }
                } else {
                    match put_file_create_new(&staged, &dest, || on_write(path)) {
                        Ok(()) => actually_created.push(path.clone()),
                        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                            already_exists = Some(path.clone());
                            break;
                        }
                        Err(err) => {
                            failure = Some((path.clone(), err));
                            break;
                        }
                    }
                }
            }
        }

        if already_exists.is_none() && failure.is_none() {
            return Ok(());
        }

        let mut rolled_back = true;
        for created in &actually_created {
            let file = self.root.join(created);
            let removed = !file.exists() || remove_file(&file).is_ok();
            rolled_back &= removed && !file.exists();
            self.remove_empty_parents(created);
        }
        for old in touched_deletions.iter().chain(&touched_overwrites) {
            let staged_old = old_files.join(old);
            let dest = self.root.join(old);
            let restored =
                put_file(&staged_old, &dest).is_ok() && fs::symlink_metadata(&dest).is_ok();
            rolled_back &= restored;
        }
        if let Some(path) = already_exists {
            if rolled_back {
                return Err(WorkspaceError::ChangedDuringRestore(vec![path]));
            }
            return Err(WorkspaceError::RestoreFailed {
                path,
                detail: "file appeared during restore".to_string(),
                rolled_back: false,
                safety_commit: safety_commit.to_string(),
            });
        }
        let Some((path, err)) = failure else {
            return Ok(());
        };
        Err(WorkspaceError::RestoreFailed {
            path,
            detail: err.to_string(),
            rolled_back,
            safety_commit: safety_commit.to_string(),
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
            Err(err) => is_absent(&err),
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
            Err(err) if is_absent(&err) => return Ok(0),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumStatEntry {
    Counts(u32, u32),
    Binary,
}

fn parse_diff_tree_numstat(raw: &[u8]) -> HashMap<String, NumStatEntry> {
    let mut map = HashMap::new();
    let mut parts = raw.split(|b| *b == 0);
    while let Some(chunk) = parts.next() {
        if chunk.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(chunk) else {
            continue;
        };
        let mut tabs = text.splitn(3, '\t');
        let (Some(add_s), Some(rem_s), Some(rest)) = (tabs.next(), tabs.next(), tabs.next()) else {
            continue;
        };
        let stat = if add_s == "-" && rem_s == "-" {
            NumStatEntry::Binary
        } else {
            match (add_s.parse::<u32>(), rem_s.parse::<u32>()) {
                (Ok(a), Ok(r)) => NumStatEntry::Counts(a, r),
                _ => continue,
            }
        };
        if rest.is_empty() {
            // Rename/copy format under `-z`: `<add>\t<rem>\t\0<old_path>\0<new_path>\0`
            let _old = parts.next();
            let Some(new_b) = parts.next() else {
                break;
            };
            if let Ok(new_s) = std::str::from_utf8(new_b) {
                map.insert(new_s.to_string(), stat);
            }
        } else {
            map.insert(rest.to_string(), stat);
        }
    }
    map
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

#[cfg(unix)]
fn clear_read_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode();
        if mode & 0o200 == 0 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200));
        }
    }
}

#[cfg(not(any(windows, unix)))]
fn clear_read_only(_path: &Path) {}

fn matches_any_glob(globs: &[String], rel: &str) -> bool {
    globs.iter().any(|g| matches_protected_glob(g, rel))
}

fn is_covered_by_skipped(skipped: &HashSet<String>, folded_path: &str) -> bool {
    if skipped.contains(folded_path) {
        return true;
    }
    for item in skipped {
        let prefix = item.trim_end_matches('/');
        if !prefix.is_empty()
            && (folded_path == prefix
                || (folded_path.starts_with(prefix)
                    && folded_path.as_bytes().get(prefix.len()) == Some(&b'/')))
        {
            return true;
        }
    }
    false
}

fn is_gitignore_name(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if cfg!(windows) {
        name.eq_ignore_ascii_case(".gitignore")
    } else {
        name == ".gitignore"
    }
}

fn is_ignore_file_name(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if cfg!(windows) {
        name.eq_ignore_ascii_case(".gitignore") || name.eq_ignore_ascii_case(".zealignore")
    } else {
        name == ".gitignore" || name == ".zealignore"
    }
}

/// Removes a file, retrying briefly because Windows virus scanners and indexers
/// hold newly written files open for a moment.
fn remove_file(path: &Path) -> std::io::Result<()> {
    clear_read_only(path);
    let mut attempt = 0;
    loop {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if is_absent(&err) => return Ok(()),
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

fn put_file_create_new(
    staged: &Path,
    dest: &Path,
    after_create: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let staged_meta = fs::symlink_metadata(staged)?;
    #[cfg(unix)]
    if is_link(&staged_meta) {
        std::os::unix::fs::symlink(fs::read_link(staged)?, dest)?;
        if let Err(err) = after_create() {
            let _ = remove_file(dest);
            return Err(err);
        }
        return Ok(());
    }
    if fs::symlink_metadata(dest).is_ok_and(|meta| meta.is_dir()) {
        fs::remove_dir(dest)?;
    }
    // Open `staged` before creating `dest` so a missing/locked staged file never
    // leaves an empty file behind.
    let mut src = fs::File::open(staged)?;
    let mut dst = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)?;
    let write_res = std::io::copy(&mut src, &mut dst).and_then(|_| {
        drop(dst);
        #[cfg(unix)]
        let _ = fs::set_permissions(dest, staged_meta.permissions());
        after_create()
    });
    if let Err(err) = write_res {
        let _ = remove_file(dest);
        return Err(err);
    }
    Ok(())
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

    #[test]
    fn file_appearing_between_plan_and_apply_aborts_and_rolls_back_only_touched_files() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().join("ws");
        fs::create_dir_all(&root).expect("mkdir");
        let repo = ShadowRepo::open(ShadowOptions {
            git: find_git(None, &root).expect("git"),
            workspace_root: root.clone(),
            shadow_dir: dir.path().join("shadow"),
            max_file_bytes: 1024,
        })
        .expect("open");

        fs::write(root.join("a.txt"), "v1").expect("write");
        fs::write(root.join("recreated.txt"), "v1").expect("write");
        let before = repo.snapshot("before", &[]).expect("snap");

        fs::write(root.join("a.txt"), "v2").expect("write");
        fs::remove_file(root.join("recreated.txt")).expect("rm");
        fs::write(root.join("new.txt"), "extra").expect("write");
        let safety = repo.snapshot("safety", &[]).expect("snap");

        let target = RestoreTarget {
            commit_oid: &before.commit_oid,
            skipped_paths: &[],
            protected_globs: &[],
        };
        let res = repo.restore_with_hook(&safety, &target, &[], || {
            // A file appears at `recreated.txt` after planning and before applying.
            fs::write(root.join("recreated.txt"), "appeared-meanwhile").expect("write");
        });
        assert!(
            matches!(res, Err(WorkspaceError::ChangedDuringRestore(ref files)) if files == &["recreated.txt"]),
            "expected ChangedDuringRestore, got {res:?}"
        );
        assert_eq!(
            fs::read(root.join("recreated.txt")).expect("read"),
            b"appeared-meanwhile",
            "newly appeared file must neither be overwritten nor deleted by rollback"
        );
        assert_eq!(fs::read(root.join("a.txt")).expect("read"), b"v2");
        assert_eq!(fs::read(root.join("new.txt")).expect("read"), b"extra");
    }

    #[test]
    fn failed_overwrite_or_create_at_any_position_rolls_back_every_touched_file() {
        for fail_idx in 0..4usize {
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
            for name in ["ov1.txt", "ov2.txt"] {
                fs::write(root.join(name), "original").expect("write");
                fs::write(old_files.join(name), "original").expect("write");
                fs::write(new_files.join(name), "target").expect("write");
            }
            for name in ["cr1.txt", "cr2.txt"] {
                fs::write(new_files.join(name), "created").expect("write");
            }
            let plan = RestoreReport {
                restored: ["ov1.txt", "ov2.txt", "cr1.txt", "cr2.txt"]
                    .map(String::from)
                    .to_vec(),
                deleted: Vec::new(),
                skipped: Vec::new(),
            };
            let covered = ["ov1.txt", "ov2.txt"].map(String::from);

            let mut seen = 0usize;
            let res = repo.apply_with_write_hook(
                &plan,
                &covered,
                &new_files,
                &old_files,
                "safety-oid",
                |path| {
                    let idx = seen;
                    seen += 1;
                    if idx == fail_idx {
                        // Simulate a partial write before failing (like a mid-copy I/O error).
                        let _ = fs::write(root.join(path), "corrupted-partial");
                        Err(std::io::Error::other("injected write failure"))
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(
                matches!(
                    res,
                    Err(WorkspaceError::RestoreFailed {
                        rolled_back: true,
                        ..
                    })
                ),
                "fail_idx={fail_idx}: got {res:?}"
            );
            for name in ["ov1.txt", "ov2.txt"] {
                assert_eq!(
                    fs::read(root.join(name)).expect("read"),
                    b"original",
                    "fail_idx={fail_idx}: {name} must be rolled back"
                );
            }
            for name in ["cr1.txt", "cr2.txt"] {
                assert!(
                    !root.join(name).exists(),
                    "fail_idx={fail_idx}: partial {name} must be removed"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_locked_staged_file_during_overwrite_and_create_rolls_back() {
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

        // Case 1: overwrite with an exclusive byte-range lock on staged file
        // (Copy opens staged, truncates dest, then fails reading staged).
        fs::write(root.join("a.txt"), "original").expect("write");
        fs::write(old_files.join("a.txt"), "original").expect("write");
        fs::write(new_files.join("a.txt"), "target").expect("write");
        let locked_ov = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(new_files.join("a.txt"))
            .expect("open staged");
        locked_ov.lock().expect("lock staged");

        let plan = RestoreReport {
            restored: vec!["a.txt".to_string()],
            deleted: Vec::new(),
            skipped: Vec::new(),
        };
        let covered = vec!["a.txt".to_string()];
        let res = repo.apply(&plan, &covered, &new_files, &old_files);
        assert!(
            matches!(
                res,
                Err(WorkspaceError::RestoreFailed {
                    rolled_back: true,
                    ..
                })
            ),
            "overwrite: got {res:?}"
        );
        assert_eq!(fs::read(root.join("a.txt")).expect("read"), b"original");
        drop(locked_ov);

        // Case 2: create_new with an exclusive byte-range lock on staged file
        // (create_new creates dest, then copy fails reading staged -> partial dest must be removed).
        fs::write(new_files.join("new.txt"), "created").expect("write");
        let locked_cr = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(new_files.join("new.txt"))
            .expect("open staged");
        locked_cr.lock().expect("lock staged");

        let plan = RestoreReport {
            restored: vec!["new.txt".to_string()],
            deleted: Vec::new(),
            skipped: Vec::new(),
        };
        let res = repo.apply(&plan, &[], &new_files, &old_files);
        assert!(
            matches!(
                res,
                Err(WorkspaceError::RestoreFailed {
                    rolled_back: true,
                    ..
                })
            ),
            "create: got {res:?}"
        );
        assert!(
            !root.join("new.txt").exists(),
            "partial file from failed create_new must be removed"
        );
        drop(locked_cr);
    }
}
