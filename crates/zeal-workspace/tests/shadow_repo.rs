use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use tempfile::TempDir;
use zeal_workspace::{
    RestoreTarget, ShadowOptions, ShadowRepo, SkipReason, Snapshot, WorkspaceError, find_git,
};

#[path = "support/git.rs"]
mod git_support;
use git_support::run_git;

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    outside: PathBuf,
    repo: ShadowRepo,
}

fn plain_canonical(path: &Path) -> PathBuf {
    let real = fs::canonicalize(path).expect("canonicalize");
    let s = real.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        real
    }
}

impl Fixture {
    fn new() -> Self {
        Self::with_max_file_bytes(1024 * 1024)
    }

    fn with_max_file_bytes(max_file_bytes: u64) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let base = plain_canonical(dir.path());
        let root = base.join("ws");
        let outside = base.join("outside");
        fs::create_dir_all(&root).expect("ws");
        fs::create_dir_all(&outside).expect("outside");
        let repo = ShadowRepo::open(ShadowOptions {
            git: find_git(None, &root).expect("git"),
            workspace_root: root.clone(),
            shadow_dir: base.join("state").join("shadow"),
            max_file_bytes,
        })
        .expect("open shadow repo");
        Self {
            _dir: dir,
            root,
            outside,
            repo,
        }
    }

    fn write(&self, rel: &str, content: impl AsRef<[u8]>) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, content).expect("write");
    }

    fn read(&self, rel: &str) -> Vec<u8> {
        fs::read(self.root.join(rel)).unwrap_or_else(|err| panic!("read {rel}: {err}"))
    }

    fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
    }

    fn snap(&self) -> Snapshot {
        self.repo.snapshot("test", &[]).expect("snapshot")
    }

    /// Takes the safety snapshot and restores `target`, as a rewind does.
    fn rewind(&self, target: &Snapshot) -> zeal_workspace::RestoreReport {
        self.rewind_with_globs(target, &[], &[])
    }

    fn rewind_with_globs(
        &self,
        target: &Snapshot,
        target_globs: &[String],
        current_globs: &[String],
    ) -> zeal_workspace::RestoreReport {
        let safety = self.repo.snapshot("test", current_globs).expect("snapshot");
        let skipped_paths: Vec<String> = target.skipped.iter().map(|s| s.path.clone()).collect();
        self.repo
            .restore(
                &safety,
                &RestoreTarget {
                    commit_oid: &target.commit_oid,
                    skipped_paths: &skipped_paths,
                    protected_globs: target_globs,
                },
                current_globs,
            )
            .expect("restore")
    }

    fn stored_names(&self, snapshot: &Snapshot) -> String {
        let git_dir = self.repo.shadow_dir().join("repo.git");
        run_git(
            &self.root,
            &[
                "--git-dir",
                git_dir.to_str().expect("utf-8 path"),
                "ls-tree",
                "-r",
                "--name-only",
                &snapshot.commit_oid,
            ],
        )
    }
}

fn skipped<'a>(snapshot: &'a Snapshot, path: &str) -> Option<&'a SkipReason> {
    snapshot
        .skipped
        .iter()
        .find(|s| s.path == path)
        .map(|s| &s.reason)
}

#[test]
fn rewind_restores_edits_deletions_and_new_files_and_can_be_undone() {
    let fx = Fixture::new();
    fx.write("a.txt", "one");
    fx.write("dir/b.txt", "bee");
    let before = fx.snap();

    fx.write("a.txt", "two");
    fs::remove_file(fx.root.join("dir/b.txt")).expect("rm");
    fx.write("new/deep/c.txt", "sea");
    let after = fx.snap();
    assert_ne!(before.tree_oid, after.tree_oid);

    let report = fx.rewind(&before);
    assert_eq!(fx.read("a.txt"), b"one");
    assert_eq!(fx.read("dir/b.txt"), b"bee");
    assert!(!fx.exists("new"), "emptied directories are removed");
    assert_eq!(report.deleted, ["new/deep/c.txt"]);

    fx.rewind(&after);
    assert_eq!(fx.read("a.txt"), b"two");
    assert!(!fx.exists("dir/b.txt"));
    assert_eq!(fx.read("new/deep/c.txt"), b"sea");
}

#[test]
fn unchanged_workspace_reuses_the_snapshot() {
    let fx = Fixture::new();
    fx.write("a.txt", "one");
    let first = fx.snap();
    assert_eq!(first, fx.snap());
}

#[test]
fn bytes_survive_regardless_of_git_attributes() {
    let fx = Fixture::new();
    let mixed = b"a\r\nb\nc\r\n$Id$\n";
    fx.write(
        ".gitattributes",
        "* text=auto eol=crlf ident\n*.bin filter=lfs working-tree-encoding=UTF-16\n",
    );
    fx.write("mixed.txt", mixed);
    fx.write("data.bin", b"\x00\xff\r\n$Id$");
    let before = fx.snap();
    fx.write("mixed.txt", "changed");
    fx.write("data.bin", "changed");
    fx.rewind(&before);
    assert_eq!(fx.read("mixed.txt"), mixed);
    assert_eq!(fx.read("data.bin"), b"\x00\xff\r\n$Id$");
}

#[test]
fn user_repository_is_never_modified_and_its_hooks_never_run() {
    let fx = Fixture::new();
    run_git(&fx.root, &["init", "-q"]);
    fx.write("tracked.txt", "v1");
    run_git(&fx.root, &["add", "."]);
    run_git(&fx.root, &["commit", "-qm", "base"]);
    let marker = fx.outside.join("hook-ran");
    for hook in [
        "post-index-change",
        "reference-transaction",
        "post-checkout",
    ] {
        fx.write(
            &format!(".git/hooks/{hook}"),
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
    }
    let state = |fx: &Fixture| {
        (
            fx.read(".git/index"),
            fx.read(".git/HEAD"),
            run_git(&fx.root, &["for-each-ref"]),
        )
    };
    let user_state = state(&fx);

    fx.write("untracked.txt", "u1");
    let before = fx.snap();
    fx.write("tracked.txt", "v2");
    fs::remove_file(fx.root.join("untracked.txt")).expect("rm");
    fx.rewind(&before);

    assert_eq!(fx.read("untracked.txt"), b"u1");
    assert_eq!(fx.read("tracked.txt"), b"v1");
    assert_eq!(state(&fx), user_state);
    assert!(!marker.exists());
}

#[test]
fn secrets_are_never_stored_or_touched() {
    let fx = Fixture::new();
    fx.write(".gitignore", "!.env\n");
    fx.write(".env", "KEY=1");
    fx.write("certs/a.PEM", "pem");
    fx.write(".zeal/hooks.toml", "x");
    fx.write("mine.private", "p");
    fx.write("a.txt", "1");
    let globs = ["*.private".to_string()];
    let before = fx.repo.snapshot("test", &globs).expect("snapshot");

    fx.write(".env", "KEY=2");
    fx.write("mine.private", "p2");
    fx.write("a.txt", "2");
    let safety = fx.repo.snapshot("test", &globs).expect("snapshot");
    let report = fx
        .repo
        .restore(
            &safety,
            &RestoreTarget {
                commit_oid: &before.commit_oid,
                skipped_paths: &[],
                protected_globs: &globs,
            },
            &globs,
        )
        .expect("restore");
    assert_eq!(report.restored, ["a.txt"]);
    assert_eq!(fx.read(".env"), b"KEY=2");
    assert_eq!(fx.read("mine.private"), b"p2");

    let names = fx.stored_names(&before);
    assert_eq!(names.lines().collect::<Vec<_>>(), [".gitignore", "a.txt"]);
}

#[test]
fn newly_ignored_and_ignored_files_are_preserved() {
    let fx = Fixture::new();
    fx.write("out.log", "first");
    fx.write("a.txt", "1");
    let before = fx.snap();
    fx.write(".zealignore", "*.log\n");
    fx.write("out.log", "second");
    fx.write("node_modules/dep/index.js", "dep");
    fx.write("a.txt", "2");

    let report = fx.rewind(&before);
    assert_eq!(fx.read("a.txt"), b"1");
    assert_eq!(fx.read("out.log"), b"second", "uncovered content is kept");
    assert_eq!(report.skipped, ["out.log"]);
    assert_eq!(fx.read("node_modules/dep/index.js"), b"dep");
}

#[test]
fn ignored_files_inside_a_replaced_directory_block_only_that_path() {
    let fx = Fixture::new();
    fx.write(".gitignore", "*.log\n");
    fx.write("thing", "file");
    fx.write("a.txt", "1");
    let before = fx.snap();
    fs::remove_file(fx.root.join("thing")).expect("rm");
    fx.write("thing/tracked.txt", "t");
    fx.write("thing/keep.log", "precious");
    fx.write("a.txt", "2");

    let report = fx.rewind(&before);
    assert_eq!(fx.read("thing/keep.log"), b"precious");
    assert_eq!(report.skipped, ["thing"]);
    assert_eq!(fx.read("a.txt"), b"1");
}

#[test]
fn file_and_directory_swaps_round_trip() {
    let fx = Fixture::new();
    fx.write("x", "file");
    let file = fx.snap();
    fs::remove_file(fx.root.join("x")).expect("rm");
    fx.write("x/y/z.txt", "dir");
    let dir = fx.snap();
    fx.rewind(&file);
    assert_eq!(fx.read("x"), b"file");
    fx.rewind(&dir);
    assert_eq!(fx.read("x/y/z.txt"), b"dir");
}

#[test]
fn large_files_are_reported_and_left_alone() {
    let fx = Fixture::with_max_file_bytes(10);
    fx.write("grow.bin", "small");
    fx.write("big.bin", "0123456789abc");
    let before = fx.snap();
    assert_eq!(skipped(&before, "big.bin"), Some(&SkipReason::TooLarge));
    fx.write("grow.bin", "now it is larger");
    let report = fx.rewind(&before);
    assert_eq!(fx.read("grow.bin"), b"now it is larger");
    assert_eq!(report.skipped, ["grow.bin"]);
}

#[test]
fn nested_repositories_are_skipped() {
    let fx = Fixture::new();
    fx.write("sub/file.txt", "inner");
    run_git(&fx.root.join("sub"), &["init", "-q"]);
    // A submodule or linked worktree has a `.git` file instead of a directory.
    fx.write("linked/.git", "gitdir: ../elsewhere\n");
    fx.write("linked/file.txt", "inner");
    fx.write("a.txt", "1");
    let before = fx.snap();
    assert!(
        before
            .skipped
            .iter()
            .all(|s| s.reason == SkipReason::NestedRepository)
    );
    assert_eq!(before.skipped.len(), 2, "{:?}", before.skipped);
    fx.write("sub/file.txt", "edited");
    fx.write("linked/file.txt", "edited");
    fx.write("a.txt", "2");
    fx.rewind(&before);
    assert_eq!(fx.read("sub/file.txt"), b"edited");
    assert_eq!(fx.read("linked/file.txt"), b"edited");
    assert_eq!(fx.read("a.txt"), b"1");
}

#[test]
fn unsupported_locations_are_refused() {
    let dir = TempDir::new().expect("tempdir");
    let root = plain_canonical(dir.path());
    let git = find_git(None, &root).expect("git");
    let open = |workspace_root: PathBuf, shadow_dir: PathBuf| {
        ShadowRepo::open(ShadowOptions {
            git: git.clone(),
            workspace_root,
            shadow_dir,
            max_file_bytes: 1,
        })
    };
    let state_err = open(root.clone(), root.join("state"))
        .err()
        .expect("state dir inside workspace must be refused");
    assert!(
        matches!(state_err, WorkspaceError::Unsupported(ref msg) if msg.contains("state directory") && msg.contains("project folder")),
        "unexpected error: {state_err:?}"
    );
    let drive = root.ancestors().last().expect("root").to_path_buf();
    let root_err = open(drive, root.join("state"))
        .err()
        .expect("filesystem root must be refused");
    assert!(
        matches!(root_err, WorkspaceError::Unsupported(ref msg) if msg.contains("filesystem root") && msg.contains("project folder")),
        "unexpected error: {root_err:?}"
    );
}

#[test]
fn a_file_that_appeared_in_the_way_is_not_overwritten() {
    let fx = Fixture::new();
    fx.write("a.txt", "1");
    fx.write("b/c.txt", "1");
    let before = fx.snap();
    fx.write("a.txt", "2");
    fs::remove_dir_all(fx.root.join("b")).expect("rm");
    let safety = fx.snap();
    fs::write(fx.root.join("b"), "in the way").expect("write");
    let report = fx
        .repo
        .restore(
            &safety,
            &RestoreTarget {
                commit_oid: &before.commit_oid,
                skipped_paths: &[],
                protected_globs: &[],
            },
            &[],
        )
        .expect("restore");
    assert_eq!(report.skipped, ["b/c.txt"]);
    assert_eq!(fx.read("b"), b"in the way");
    assert_eq!(fx.read("a.txt"), b"1");
}

#[test]
fn edits_made_after_the_safety_snapshot_abort_the_restore() {
    let fx = Fixture::new();
    fx.write("a.txt", "1");
    let before = fx.snap();
    fx.write("a.txt", "2");
    let safety = fx.snap();
    fx.write("a.txt", "edited by the user meanwhile");
    assert!(matches!(
        fx.repo.restore(
            &safety,
            &RestoreTarget {
                commit_oid: &before.commit_oid,
                skipped_paths: &[],
                protected_globs: &[],
            },
            &[],
        ),
        Err(WorkspaceError::ChangedDuringRestore(_))
    ));
    assert_eq!(fx.read("a.txt"), b"edited by the user meanwhile");
}

#[test]
fn corrupt_index_is_rebuilt() {
    let fx = Fixture::new();
    fx.write("a.txt", "1");
    let first = fx.snap();
    for entry in fs::read_dir(fx.repo.shadow_dir().join("tmp")).expect("tmp") {
        fs::write(entry.expect("entry").path(), "junk").expect("corrupt");
    }
    assert_eq!(fx.snap().tree_oid, first.tree_oid);
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    fn junction(link: &Path, target: &Path) {
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("mklink");
        assert!(status.success());
    }

    #[test]
    fn junctions_out_of_the_workspace_are_neither_read_nor_written() {
        let fx = Fixture::new();
        fs::write(fx.outside.join("f.txt"), "outside").expect("write");
        fx.write("dir/f.txt", "inside");
        let before = fx.snap();
        fs::remove_dir_all(fx.root.join("dir")).expect("rm");
        junction(&fx.root.join("dir"), &fx.outside);

        let safety = fx.snap();
        assert_eq!(skipped(&safety, "dir/f.txt"), Some(&SkipReason::Link));
        let report = fx
            .repo
            .restore(
                &safety,
                &RestoreTarget {
                    commit_oid: &before.commit_oid,
                    skipped_paths: &[],
                    protected_globs: &[],
                },
                &[],
            )
            .expect("restore");
        assert_eq!(report.skipped, ["dir/f.txt"]);
        assert_eq!(
            fs::read(fx.outside.join("f.txt")).expect("read"),
            b"outside"
        );
    }

    #[test]
    fn locked_files_abort_before_anything_changes() {
        let fx = Fixture::new();
        fx.write("a.txt", "1");
        fx.write("b.txt", "1");
        let before = fx.snap();
        fx.write("a.txt", "2");
        fx.write("b.txt", "2");
        let safety = fx.snap();
        // Readable by others, but not writable or deletable, like a running program.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(fx.root.join("b.txt"))
            .expect("lock");
        match fx.repo.restore(
            &safety,
            &RestoreTarget {
                commit_oid: &before.commit_oid,
                skipped_paths: &[],
                protected_globs: &[],
            },
            &[],
        ) {
            Err(WorkspaceError::Locked(files)) => assert_eq!(files, ["b.txt"]),
            other => panic!("expected Locked, got {other:?}"),
        }
        assert_eq!(fx.read("a.txt"), b"2", "nothing may change");
        drop(lock);
        fx.repo
            .restore(
                &safety,
                &RestoreTarget {
                    commit_oid: &before.commit_oid,
                    skipped_paths: &[],
                    protected_globs: &[],
                },
                &[],
            )
            .expect("works once unlocked");
        assert_eq!(fx.read("b.txt"), b"1");
    }

    #[test]
    fn exclusively_locked_file_does_not_fail_the_snapshot() {
        let fx = Fixture::new();
        fx.write("a.txt", "1");
        fx.write("db.lock", "x");
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(fx.root.join("db.lock"))
            .expect("lock");
        let snapshot = fx.snap();
        assert_eq!(skipped(&snapshot, "db.lock"), Some(&SkipReason::Unreadable));
    }

    #[test]
    fn long_paths_case_renames_and_read_only_files_round_trip() {
        let fx = Fixture::new();
        let long = format!("{}/f.txt", vec!["d".repeat(60); 5].join("/"));
        fx.write(&long, "long");
        fx.write("Name.txt", "v1");
        fx.write("ro.txt", "v1");
        let before = fx.snap();

        fx.write(&long, "changed");
        fs::rename(fx.root.join("Name.txt"), fx.root.join("name.txt")).expect("rename");
        fx.write("ro.txt", "v2");
        let mut permissions = fs::metadata(fx.root.join("ro.txt"))
            .expect("meta")
            .permissions();
        permissions.set_readonly(true);
        fs::set_permissions(fx.root.join("ro.txt"), permissions).expect("read-only");

        fx.rewind(&before);
        assert_eq!(fx.read(&long), b"long");
        assert_eq!(fx.read("ro.txt"), b"v1");
        let names: Vec<String> = fs::read_dir(&fx.root)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"Name.txt".to_string()), "{names:?}");
    }

    #[test]
    fn file_locked_at_checkpoint_time_is_not_deleted_on_restore() {
        let fx = Fixture::new();
        fx.write("a.txt", "1");
        fx.write("db.lock", "important");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(fx.root.join("db.lock"))
            .expect("lock");
        let before = fx.snap();
        assert_eq!(skipped(&before, "db.lock"), Some(&SkipReason::Unreadable));
        drop(lock);

        fx.write("a.txt", "2");
        let report = fx.rewind(&before);
        assert_eq!(fx.read("a.txt"), b"1");
        assert_eq!(
            fx.read("db.lock"),
            b"important",
            "file skipped at target checkpoint must not be deleted"
        );
        assert!(
            report.skipped.iter().any(|p| p == "db.lock"),
            "{:?}",
            report.skipped
        );
    }

    #[test]
    fn file_locked_at_target_checkpoint_is_not_restored_with_stale_v1() {
        let fx = Fixture::new();
        fx.write("f.txt", "v1");
        let _s1 = fx.snap();

        fx.write("f.txt", "v2");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(fx.root.join("f.txt"))
            .expect("lock");
        let s2 = fx.snap();
        assert_eq!(skipped(&s2, "f.txt"), Some(&SkipReason::Unreadable));
        drop(lock);

        fx.write("f.txt", "v3");
        let report = fx.rewind(&s2);
        assert_eq!(
            fx.read("f.txt"),
            b"v3",
            "stale v1 from target checkpoint must not overwrite v3"
        );
        assert!(
            report.skipped.iter().any(|p| p == "f.txt"),
            "{:?}",
            report.skipped
        );
    }

    #[test]
    fn gitignore_matches_case_insensitively_on_windows() {
        let fx = Fixture::new();
        fx.write(".gitignore", "Logs/\n");
        fx.write("logs/app.log", "keep");
        fx.write("a.txt", "1");
        let before = fx.snap();

        fx.write("a.txt", "2");
        fx.write("logs/app.log", "keep-updated");
        let report = fx.rewind(&before);
        assert_eq!(fx.read("a.txt"), b"1");
        assert_eq!(fx.read("logs/app.log"), b"keep-updated");
        assert!(report.deleted.is_empty(), "{:?}", report.deleted);

        let names = fx.stored_names(&before);
        assert!(!names.contains("app.log"), "ignored file stored: {names}");
    }
}

#[test]
fn data_db_ignored_at_checkpoint_is_not_deleted_when_gitignore_changes_later() {
    let fx = Fixture::new();
    fx.write(".gitignore", "data.db\n");
    fx.write("data.db", "precious");
    fx.write("a.txt", "1");
    let before = fx.snap();

    // Later `.gitignore` stops ignoring `data.db`.
    fx.write(".gitignore", "");
    fx.write("a.txt", "2");
    let report = fx.rewind(&before);
    assert_eq!(fx.read("a.txt"), b"1");
    assert_eq!(fx.read(".gitignore"), b"data.db\n");
    assert_eq!(
        fx.read("data.db"),
        b"precious",
        "file ignored at target checkpoint must not be deleted"
    );
    assert!(
        report.skipped.iter().any(|p| p == "data.db"),
        "{:?}",
        report.skipped
    );
}

#[test]
fn target_file_matching_user_glob_is_created_if_absent_on_disk() {
    let fx = Fixture::new();
    fx.write("notes.secret", "v1");
    let before = fx.snap();

    fs::remove_file(fx.root.join("notes.secret")).expect("rm");
    let globs = vec!["*.secret".to_string()];
    let report = fx.rewind_with_globs(&before, &[], &globs);
    assert_eq!(report.restored, ["notes.secret"]);
    assert_eq!(fx.read("notes.secret"), b"v1");
}

#[test]
fn skipped_directory_covers_everything_below_it_but_not_siblings() {
    let fx = Fixture::new();
    fx.write("vendor/lib.rs", "vendored");
    run_git(&fx.root.join("vendor"), &["init", "-q"]);
    fx.write("a.txt", "1");
    let before = fx.snap();
    assert!(
        before
            .skipped
            .iter()
            .any(|s| s.path == "vendor/" && s.reason == SkipReason::NestedRepository),
        "{:?}",
        before.skipped
    );

    // Remove vendor/.git so safety snapshot now tracks vendor/lib.rs, and also create vendor2/x.txt.
    fs::remove_dir_all(fx.root.join("vendor").join(".git")).expect("rm nested .git");
    fx.write("vendor2/x.txt", "sibling");
    fx.write("a.txt", "2");

    let report = fx.rewind(&before);
    assert_eq!(fx.read("a.txt"), b"1");
    assert_eq!(
        fx.read("vendor/lib.rs"),
        b"vendored",
        "file inside skipped directory must not be deleted"
    );
    assert!(
        !fx.exists("vendor2/x.txt"),
        "sibling directory `vendor2/` must not be covered by `vendor/`"
    );
    assert!(
        report.skipped.iter().any(|p| p == "vendor/lib.rs"),
        "{:?}",
        report.skipped
    );
}

#[test]
fn target_ignore_files_handle_utf8_bom_and_latin1_comments() {
    let fx = Fixture::new();
    // UTF-8 BOM + Latin-1 comment (0xe9 = 'é') + pattern `*.tmp`.
    let mut zealignore = vec![0xEF, 0xBB, 0xBF];
    zealignore.extend_from_slice(b"# caf\xe9\n*.tmp\n");
    fx.write(".zealignore", &zealignore);
    fx.write("keep.tmp", "precious");
    fx.write("a.txt", "1");
    let before = fx.snap();

    fx.write(".zealignore", "");
    fx.write("a.txt", "2");
    let report = fx.rewind(&before);
    assert_eq!(fx.read("a.txt"), b"1");
    assert_eq!(
        fx.read("keep.tmp"),
        b"precious",
        "file ignored by BOM + Latin-1 .zealignore must survive rewind"
    );
    assert!(
        report.skipped.iter().any(|p| p == "keep.tmp"),
        "{:?}",
        report.skipped
    );
}

#[test]
fn zealignore_negation_of_default_exclude_deletes_new_files_in_target_dir() {
    let fx = Fixture::new();
    fx.write(".zealignore", "!target/\n");
    fx.write("a.txt", "1");
    let before = fx.snap();

    fx.write("target/generated.txt", "new-file");
    fx.write("a.txt", "2");
    let report = fx.rewind(&before);
    assert_eq!(fx.read("a.txt"), b"1");
    assert!(
        !fx.exists("target/generated.txt"),
        "file under un-ignored target/ created after checkpoint must be deleted: {report:?}"
    );
}

#[test]
fn target_globs_protect_file_even_when_current_globs_are_empty() {
    let fx = Fixture::new();
    let target_globs = vec!["*.secret".to_string()];
    fx.write("keep.secret", "secret-val");
    fx.write("a.txt", "1");
    let before = fx.repo.snapshot("before", &target_globs).expect("snap");

    fx.write("a.txt", "2");
    let report = fx.rewind_with_globs(&before, &target_globs, &[]);
    assert_eq!(fx.read("a.txt"), b"1");
    assert_eq!(
        fx.read("keep.secret"),
        b"secret-val",
        "file protected by target globs must survive even when current globs are empty"
    );
    assert!(
        report.skipped.iter().any(|p| p == "keep.secret"),
        "{:?}",
        report.skipped
    );
}

#[test]
fn diff_since_snapshot_isolates_turn_edits_and_excludes_secrets() {
    use zeal_workspace::{ReviewFileKind, ReviewUnavailableReason};

    let fx = Fixture::new();
    // Pre-existing dirty file present before the turn starts.
    fx.write("preexisting.txt", "before turn\n");
    fx.write("src/lib.rs", "line 1\nline 2\n");
    fx.write("old_name.txt", "rename me\nline 2\nline 3\nline 4\n");
    let before = fx.snap();

    // Edits made during the turn:
    fx.write("src/lib.rs", "line 1\nline 2 edited\nline 3 added\n");
    fs::write(fx.root.join("icon.bin"), [0u8, 159, 146, 150, 0, 1, 2]).expect("write bin");
    fx.write(".env", "API_KEY=supersecret\n");
    fx.write(".claude/settings.json", "{\"danger\":true}\n");
    fs::rename(fx.root.join("old_name.txt"), fx.root.join("new_name.txt")).expect("rename");

    let diff = fx
        .repo
        .diff_since_snapshot(&before, &[], 100)
        .expect("diff_since_snapshot");

    assert!(!diff.partial);
    assert_eq!(diff.total_files, 3);
    assert_eq!(diff.total_added, 2);
    assert_eq!(diff.total_removed, 1);

    // Pre-existing untouched file, `.env`, and `.claude/*` must not appear.
    assert!(
        !diff
            .files
            .iter()
            .any(|f| f.path == "preexisting.txt" || f.path == ".env" || f.path.contains(".claude")),
        "unexpected excluded files: {:?}",
        diff.files
    );

    let lib = diff
        .files
        .iter()
        .find(|f| f.path == "src/lib.rs")
        .expect("src/lib.rs");
    assert_eq!(lib.kind, ReviewFileKind::Modified);
    assert_eq!(lib.added_lines, Some(2));
    assert_eq!(lib.removed_lines, Some(1));
    assert_eq!(lib.unavailable, None);

    let bin = diff
        .files
        .iter()
        .find(|f| f.path == "icon.bin")
        .expect("icon.bin");
    assert_eq!(bin.kind, ReviewFileKind::Added);
    assert_eq!(bin.added_lines, None);
    assert_eq!(bin.removed_lines, None);
    assert_eq!(bin.unavailable, Some(ReviewUnavailableReason::Binary));

    let renamed = diff
        .files
        .iter()
        .find(|f| f.path == "new_name.txt")
        .expect("new_name.txt");
    assert_eq!(renamed.kind, ReviewFileKind::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("old_name.txt"));
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn read_only_file_is_replaced_on_unix() {
        let fx = Fixture::new();
        fx.write("ro.txt", "v1");
        let before = fx.snap();
        fx.write("ro.txt", "v2");
        fs::set_permissions(fx.root.join("ro.txt"), fs::Permissions::from_mode(0o444))
            .expect("chmod 0444");

        fx.rewind(&before);
        assert_eq!(fx.read("ro.txt"), b"v1");
    }
}
