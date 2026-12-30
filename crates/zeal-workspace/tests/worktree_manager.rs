use std::path::Path;
use tempfile::TempDir;
use zeal_workspace::{
    CleanRemoval, WorkspaceError, WorktreeInfo, WorktreeManager, checkout_state, find_git,
    resolve_worktree_execution_dir, switch_branch,
};

#[path = "support/git.rs"]
mod git_support;
use git_support::run_git;

fn init_repo_with_commit(dir: &Path) {
    run_git(dir, &["init"]);
    std::fs::write(dir.join("README.md"), "hello\n").expect("write README");
    run_git(dir, &["add", "README.md"]);
    run_git(dir, &["commit", "-m", "initial"]);
}

#[test]
fn create_list_edit_and_remove_worktree_isolated_from_primary() {
    let dir = TempDir::new().expect("tempdir");
    init_repo_with_commit(dir.path());
    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git, dir.path().to_path_buf()).expect("WorktreeManager");

    let info = mgr.create("sess1", "wt-alpha").expect("create worktree");
    assert_eq!(info.id, "wt-alpha");
    assert_eq!(info.branch, "zeal/sess1/wt-alpha");
    assert!(
        info.path
            .ends_with(Path::new(".zeal").join("worktrees").join("wt-alpha"))
    );
    assert!(info.path.is_dir());

    // Editing inside the worktree must not touch the primary checkout.
    std::fs::write(info.path.join("isolated.txt"), "worktree-only\n").expect("write isolated");
    assert!(!dir.path().join("isolated.txt").exists());

    let listed = mgr.list().expect("list worktrees");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "wt-alpha");
    assert_eq!(listed[0].branch, "zeal/sess1/wt-alpha");
    assert_eq!(listed[0].base_oid, info.base_oid);

    mgr.remove("wt-alpha", &info.path, true)
        .expect("remove worktree");
    assert!(!info.path.exists());
    assert!(mgr.list().expect("list after remove").is_empty());

    // Branch must also be deleted.
    let branches = run_git(dir.path(), &["branch", "--list", "zeal/sess1/wt-alpha"]);
    assert!(
        branches.trim().is_empty(),
        "branch should be deleted after remove"
    );
}

#[test]
fn create_refuses_a_worktree_directory_that_is_a_link() {
    for linked in [".zeal", ".zeal/worktrees"] {
        let dir = TempDir::new().expect("tempdir");
        let outside = TempDir::new().expect("outside");
        init_repo_with_commit(dir.path());
        let link = dir.path().join(linked);
        std::fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link.components().collect::<std::path::PathBuf>())
            .arg(outside.path())
            .output()
            .is_ok_and(|out| out.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(outside.path(), &link).is_ok();
        assert!(made, "failed to create a link");

        let git = find_git(None, dir.path()).expect("find git");
        let mgr = WorktreeManager::new(git, dir.path().to_path_buf()).expect("manager");
        assert!(matches!(
            mgr.create("sess1", "wt-1"),
            Err(WorkspaceError::Unsupported(_))
        ));
        let created = std::fs::read_dir(outside.path()).expect("read").count();
        assert_eq!(created, 0);
    }
}

#[test]
fn create_rejects_invalid_id_traversal() {
    let dir = TempDir::new().expect("tempdir");
    init_repo_with_commit(dir.path());
    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git, dir.path().to_path_buf()).expect("WorktreeManager");

    for bad in [
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "",
        "-flag",
        &"a".repeat(49),
    ] {
        let err = mgr
            .create("sess1", bad)
            .expect_err(&format!("should reject id {bad:?}"));
        assert!(
            matches!(err, WorkspaceError::Unsupported(_)),
            "expected Unsupported for {bad:?}, got {err:?}"
        );
    }
    let err = mgr
        .create("../bad", "ok")
        .expect_err("should reject bad session_short");
    assert!(matches!(err, WorkspaceError::Unsupported(_)));
}

#[test]
fn create_does_not_execute_repo_post_checkout_hook() {
    let dir = TempDir::new().expect("tempdir");
    init_repo_with_commit(dir.path());
    let marker = dir.path().join("hook-ran.txt");
    let hooks_dir = dir.path().join(".git").join("hooks");
    std::fs::create_dir_all(&hooks_dir).expect("mkdir hooks");
    let hook_path = hooks_dir.join("post-checkout");
    let script = format!("#!/bin/sh\necho pwned > \"{}\"\n", marker.display());
    std::fs::write(&hook_path, script).expect("write hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod hook");
    }

    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git, dir.path().to_path_buf()).expect("WorktreeManager");
    let _info = mgr.create("sess3", "wt-hook").expect("create");
    assert!(!marker.exists(), "post-checkout hook must never execute");
}

#[test]
fn remove_force_cleans_up_prunable_manually_deleted_worktree_and_branch() {
    let dir = TempDir::new().expect("tempdir");
    init_repo_with_commit(dir.path());
    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git, dir.path().to_path_buf()).expect("WorktreeManager");

    let info = mgr.create("sess4", "wt-stale").expect("create");
    std::fs::remove_dir_all(&info.path).expect("manually delete dir");

    mgr.remove("wt-stale", &info.path, true)
        .expect("force remove prunable worktree must succeed");

    let branches = run_git(dir.path(), &["branch", "--list", "zeal/sess4/wt-stale"]);
    assert!(
        branches.trim().is_empty(),
        "branch should be deleted after force remove of prunable worktree"
    );

    let worktrees = run_git(dir.path(), &["worktree", "list", "--porcelain"]);
    assert!(
        !worktrees.contains("wt-stale"),
        "stale worktree metadata should be pruned"
    );
}

fn manager(dir: &TempDir) -> WorktreeManager {
    init_repo_with_commit(dir.path());
    std::fs::write(dir.path().join(".gitignore"), "*.log\n").expect("write .gitignore");
    run_git(dir.path(), &["add", ".gitignore"]);
    run_git(dir.path(), &["commit", "-m", "ignore logs"]);
    let git = find_git(None, dir.path()).expect("find git");
    WorktreeManager::new(git, dir.path().to_path_buf()).expect("WorktreeManager")
}

fn commit_file(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), name).expect("write file");
    run_git(dir, &["add", name]);
    run_git(dir, &["commit", "-m", name]);
}

fn clean_up(mgr: &WorktreeManager, info: &WorktreeInfo) -> CleanRemoval {
    mgr.remove_if_clean(&info.id, &info.path, &info.branch)
        .expect("cleanup")
}

fn assert_kept(mgr: &WorktreeManager, info: &WorktreeInfo, why: &str) {
    match clean_up(mgr, info) {
        CleanRemoval::Kept(reason) => assert!(reason.contains(why), "{reason}"),
        other => panic!("expected the worktree to be kept ({why}), got {other:?}"),
    }
    assert!(info.path.join("README.md").exists(), "files were deleted");
}

#[test]
fn cleanup_removes_only_worktrees_without_work_of_their_own() {
    let dir = TempDir::new().expect("tempdir");
    let mgr = manager(&dir);

    let clean = mgr.create("sess", "clean").expect("create");
    assert_eq!(clean_up(&mgr, &clean), CleanRemoval::Removed);
    assert!(!clean.path.exists());
    assert!(run_git(dir.path(), &["branch", "--list", &clean.branch]).is_empty());
    assert_eq!(clean_up(&mgr, &clean), CleanRemoval::Gone);

    let staged = mgr.create("sess", "staged").expect("create");
    std::fs::write(staged.path.join("new.txt"), "wip").expect("write");
    // The user's settings must not hide untracked files.
    run_git(dir.path(), &["config", "status.showUntrackedFiles", "no"]);
    assert_kept(&mgr, &staged, "not committed");
    run_git(&staged.path, &["add", "new.txt"]);
    assert_kept(&mgr, &staged, "not committed");

    let ignored = mgr.create("sess", "ignored").expect("create");
    std::fs::write(ignored.path.join("notes.log"), "notes").expect("write");
    assert_kept(&mgr, &ignored, "ignores");

    let ahead = mgr.create("sess", "ahead").expect("create");
    commit_file(&ahead.path, "ahead.txt");
    assert_kept(&mgr, &ahead, "not merged");
    // Commits stay reachable only from the branch if the worktree goes back.
    run_git(&ahead.path, &["checkout", "--detach", "HEAD~1"]);
    assert_kept(&mgr, &ahead, "not merged");

    let detached = mgr.create("sess", "detached").expect("create");
    run_git(&detached.path, &["checkout", "--detach"]);
    commit_file(&detached.path, "detached.txt");
    assert_kept(&mgr, &detached, "not merged");
    run_git(dir.path(), &["merge", &head_of(&detached.path)]);
    assert_eq!(clean_up(&mgr, &detached), CleanRemoval::Removed);
}

fn head_of(dir: &Path) -> String {
    run_git(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

#[test]
fn cleanup_checks_the_branch_of_a_worktree_whose_folder_is_gone() {
    let dir = TempDir::new().expect("tempdir");
    let mgr = manager(&dir);
    let empty = mgr.create("sess", "empty").expect("create");
    let ahead = mgr.create("sess", "ahead").expect("create");
    commit_file(&ahead.path, "ahead.txt");
    let detached = mgr.create("sess", "detached").expect("create");
    run_git(&detached.path, &["checkout", "--detach"]);
    commit_file(&detached.path, "detached.txt");
    for info in [&empty, &ahead, &detached] {
        std::fs::remove_dir_all(&info.path).expect("delete folder");
    }
    assert_eq!(clean_up(&mgr, &empty), CleanRemoval::Removed);
    assert!(run_git(dir.path(), &["branch", "--list", &empty.branch]).is_empty());
    // Also after another one was removed, git still knows the commits that are on no branch.
    match clean_up(&mgr, &detached) {
        CleanRemoval::Kept(reason) => assert!(reason.contains("not merged"), "{reason}"),
        other => panic!("expected the worktree to be kept, got {other:?}"),
    }
    assert!(matches!(clean_up(&mgr, &ahead), CleanRemoval::Kept(_)));
    assert!(!run_git(dir.path(), &["branch", "--list", &ahead.branch]).is_empty());
}

#[test]
fn cleanup_leaves_other_folders_and_links_alone() {
    let dir = TempDir::new().expect("tempdir");
    let mgr = manager(&dir);

    // A folder that git does not know, and a record that points somewhere else.
    let stranger = WorktreeInfo {
        id: "stranger".to_string(),
        path: mgr.worktrees_dir().join("stranger"),
        branch: "zeal/sess/stranger".to_string(),
        base_oid: String::new(),
    };
    std::fs::create_dir_all(&stranger.path).expect("folder");
    std::fs::write(stranger.path.join("README.md"), "mine").expect("write");
    assert_kept(&mgr, &stranger, "does not know");
    let elsewhere = WorktreeInfo {
        path: dir.path().to_path_buf(),
        ..stranger
    };
    assert_kept(&mgr, &elsewhere, "not in the worktree folder");

    // The folder of all worktrees moved away behind a link.
    let info = mgr.create("sess", "linked").expect("create");
    let moved = dir.path().join("moved");
    std::fs::rename(mgr.worktrees_dir(), &moved).expect("move");
    link_dir(&mgr.worktrees_dir(), &moved);
    assert_kept(&mgr, &info, "link");
}

#[test]
fn worktree_execution_dir_handles_subdirectories_spaces_unicode_and_escapes() {
    let temp = TempDir::new().expect("tempdir");
    let repo = temp.path().join("repo spaces café");
    let sub = repo.join("sub dir café");
    std::fs::create_dir_all(&sub).expect("create unicode subdir");
    run_git(&repo, &["init"]);
    std::fs::write(sub.join("app.txt"), "initial\n").expect("write app.txt");
    run_git(&repo, &["add", "-A"]);
    run_git(&repo, &["commit", "-m", "initial"]);

    let git = find_git(None, &sub).expect("find git");
    let mgr = WorktreeManager::new(git, sub.clone()).expect("manager from subdir");
    let wt = mgr.create("sess-u", "wt-uni").expect("create worktree");

    let listed = mgr.list().expect("list worktrees");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, wt.path);

    let resolved = resolve_worktree_execution_dir(&sub, mgr.repo_root(), &wt.path);
    assert_eq!(resolved, wt.path.join("sub dir café"));

    // Sibling prefix sharing name must not match as a subdirectory.
    let sibling = temp.path().join("repo spaces café-other").join("sub");
    assert_eq!(
        resolve_worktree_execution_dir(&sibling, mgr.repo_root(), &wt.path),
        wt.path
    );

    // Non-existent subdir inside the worktree falls back to worktree root.
    let missing_sub = repo.join("untracked-only-dir");
    std::fs::create_dir_all(&missing_sub).expect("create untracked dir");
    assert_eq!(
        resolve_worktree_execution_dir(&missing_sub, mgr.repo_root(), &wt.path),
        wt.path
    );

    // Parent traversal in session path must not escape the worktree.
    let escaped = sub.join("..").join("..");
    assert_eq!(
        resolve_worktree_execution_dir(&escaped, mgr.repo_root(), &wt.path),
        wt.path
    );

    // Symlink/junction inside the worktree pointing outside must fall back to worktree root.
    let outside = TempDir::new().expect("outside");
    let wt_link = wt.path.join("link-out");
    let orig_link = repo.join("link-out");
    std::fs::create_dir_all(&orig_link).expect("create orig dir");
    link_dir(&wt_link, outside.path());
    assert_eq!(
        resolve_worktree_execution_dir(&orig_link, mgr.repo_root(), &wt.path),
        wt.path
    );
}

fn link_dir(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("mklink /J");
        assert!(output.status.success(), "mklink /J failed");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("symlink");
}

fn rooted(mgr: &WorktreeManager, root: &Path) -> WorktreeManager {
    let root = std::fs::canonicalize(root).expect("canonical root");
    let plain = root
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    mgr.clone().with_root(Some(plain.into()))
}

#[test]
fn worktrees_under_a_custom_root_and_the_default_stay_removable_from_each_other() {
    let dir = TempDir::new().expect("tempdir");
    let root = TempDir::new().expect("root");
    let default = manager(&dir);
    let old = default.create("sess", "old").expect("create");
    let custom = rooted(&default, root.path());

    let new = custom.create("sess", "new").expect("create");
    assert_eq!(new.path.parent(), Some(custom.worktrees_dir().as_path()));
    assert!(
        custom
            .worktrees_dir()
            .starts_with(custom.worktrees_dir().parent().expect("root"))
    );
    assert_ne!(custom.worktrees_dir(), default.worktrees_dir());
    // The setting changed, in both directions.
    assert_eq!(clean_up(&custom, &old), CleanRemoval::Removed);
    default.remove("new", &new.path, false).expect("remove");
    assert!(!new.path.exists());
    assert!(
        !custom.worktrees_dir().exists(),
        "the empty folder of the repository stays"
    );
    assert!(root.path().is_dir(), "the root is never removed");

    let again = custom.create("sess", "again").expect("create");
    assert_eq!(clean_up(&default, &again), CleanRemoval::Removed);
}

#[test]
fn a_custom_root_creates_nothing_in_the_repository() {
    let dir = TempDir::new().expect("tempdir");
    let root = TempDir::new().expect("root");
    let custom = rooted(&manager(&dir), root.path());
    custom.create("sess", "one").expect("create");
    assert!(!dir.path().join(".zeal").exists());

    let gone = custom.clone().with_root(Some(root.path().join("missing")));
    assert!(gone.create("sess", "two").is_err());
    assert!(!root.path().join("missing").exists());
    assert!(!dir.path().join(".zeal").exists());
}

#[test]
fn existing_targets_links_and_foreign_paths_are_refused() {
    let dir = TempDir::new().expect("tempdir");
    let root = TempDir::new().expect("root");
    let outside = TempDir::new().expect("outside");
    let default = manager(&dir);
    let custom = rooted(&default, root.path());

    // Git would accept an empty folder that is already there.
    for mgr in [&default, &custom] {
        let taken = mgr.worktrees_dir().join("taken");
        std::fs::create_dir_all(&taken).expect("folder");
        assert!(matches!(
            mgr.create("sess", "taken"),
            Err(WorkspaceError::Unsupported(_))
        ));
        assert_eq!(std::fs::read_dir(&taken).expect("read").count(), 0);
        std::fs::remove_dir(&taken).expect("remove");
    }

    let swapped = custom.create("sess", "swapped").expect("create");
    let moved = outside.path().join("swapped");
    std::fs::rename(&swapped.path, &moved).expect("move");
    link_dir(&swapped.path, &moved);
    assert_kept(&custom, &swapped, "link");
    assert!(custom.remove("swapped", &swapped.path, true).is_err());
    assert!(moved.join("README.md").exists());

    let other_dir = TempDir::new().expect("other");
    let other = manager(&other_dir);
    let foreign = other.create("sess", "foreign").expect("create");
    for force in [false, true] {
        assert!(default.remove("foreign", &foreign.path, force).is_err());
    }
    assert!(foreign.path.exists());

    let linked_root = TempDir::new().expect("linked root");
    let linked = rooted(&default, linked_root.path());
    link_dir(&linked.worktrees_dir(), outside.path());
    assert!(matches!(
        linked.create("sess", "via-link"),
        Err(WorkspaceError::Unsupported(_))
    ));
    assert!(!outside.path().join("via-link").exists());
}

#[test]
fn cleanup_keeps_a_worktree_while_its_custom_root_is_away() {
    let dir = TempDir::new().expect("tempdir");
    let root = TempDir::new().expect("root");
    let custom = rooted(&manager(&dir), root.path());
    let info = custom.create("sess", "away").expect("create");
    // As an unplugged drive: the files still exist, but cannot be looked at.
    let aside = root.path().with_extension("aside");
    std::fs::rename(root.path(), &aside).expect("unplug");
    assert_unavailable(&custom, &info);
    std::fs::rename(&aside, root.path()).expect("plug in");

    // As a drive mounted on a folder: the root stays, what was in it does not.
    let repo_folder = custom.worktrees_dir();
    std::fs::rename(&repo_folder, &aside).expect("unmount");
    assert_unavailable(&custom, &info);
    std::fs::rename(&aside, &repo_folder).expect("mount");

    let worktrees = run_git(dir.path(), &["worktree", "list", "--porcelain"]);
    assert!(worktrees.contains(&info.branch), "{worktrees}");
    assert_eq!(clean_up(&custom, &info), CleanRemoval::Removed);
}

/// Neither cleanup nor discard may forget a worktree that cannot be looked at.
fn assert_unavailable(mgr: &WorktreeManager, info: &WorktreeInfo) {
    let kept = clean_up(mgr, info);
    assert!(matches!(&kept, CleanRemoval::Kept(reason) if reason.contains("not available")));
    for force in [false, true] {
        let err = mgr.remove(&info.id, &info.path, force).expect_err("kept");
        assert!(err.to_string().contains("not available"), "{err}");
    }
    let dir = mgr.repo_root();
    let worktrees = run_git(dir, &["worktree", "list", "--porcelain"]);
    assert!(worktrees.contains(&info.branch), "{worktrees}");
    assert!(
        !run_git(dir, &["branch", "--list", &info.branch])
            .trim()
            .is_empty()
    );
}

#[test]
fn switch_keeps_uncommitted_and_unreachable_work() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    init_repo_with_commit(root);
    run_git(root, &["branch", "-M", "main"]);
    run_git(root, &["switch", "-q", "-c", "topic"]);
    std::fs::write(root.join("local.env"), "theirs\n").expect("write");
    run_git(root, &["add", "local.env"]);
    run_git(root, &["commit", "-qm", "topic"]);
    run_git(root, &["switch", "-q", "main"]);
    run_git(root, &["branch", "busy"]);
    let git = find_git(None, root).expect("find git");
    let mgr = WorktreeManager::new(git.clone(), root.to_path_buf()).expect("manager");
    let other = TempDir::new().expect("tempdir");
    let busy = other.path().join("busy");
    run_git(
        root,
        &["worktree", "add", "-q", &busy.to_string_lossy(), "busy"],
    );
    let head = || {
        run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim()
            .to_string()
    };
    let refused = |branch: &str, expected: &str| {
        let err = switch_branch(&git, root, branch)
            .expect_err(branch)
            .to_string();
        assert!(err.contains(expected), "{branch}: {err}");
    };

    let state = checkout_state(&git, root).expect("state");
    let names: Vec<_> = state.branches.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["busy", "main", "topic"]);
    assert_eq!(state.current.as_deref(), Some("main"));
    assert!(!state.dirty);
    assert!(state.branches[0].checked_out_at.is_some());
    assert!(state.branches[1].checked_out_at.is_none());

    refused("busy", "worktree");
    refused("--force", "no local branch");
    // Windows also finds this ref, and git would then be on a branch with a wrong name.
    refused("Topic", "no local branch");

    std::fs::write(root.join("README.md"), "edited\n").expect("edit");
    assert!(checkout_state(&git, root).expect("state").dirty);
    refused("topic", "uncommitted");
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).expect("read"),
        "edited\n"
    );
    run_git(root, &["checkout", "-q", "README.md"]);

    // An ignored file of the same name is not replaced.
    std::fs::write(root.join(".git/info/exclude"), "local.env\n").expect("exclude");
    std::fs::write(root.join("local.env"), "mine\n").expect("write");
    refused("topic", "local.env");
    assert_eq!(
        std::fs::read_to_string(root.join("local.env")).expect("read"),
        "mine\n"
    );
    std::fs::remove_file(root.join("local.env")).expect("remove");

    // A worktree from another branch leaves this checkout alone.
    let info = mgr
        .create_from("sess1", "wt-topic", Some("topic"))
        .expect("create");
    assert!(info.path.join("local.env").is_file());
    assert!(!root.join("local.env").exists());
    assert_eq!(head(), "main");

    switch_branch(&git, root, "topic").expect("switch");
    assert_eq!(head(), "topic");

    // Commits that only a detached HEAD holds are not left behind.
    run_git(root, &["switch", "-q", "--detach"]);
    std::fs::write(root.join("README.md"), "detached\n").expect("edit");
    run_git(root, &["commit", "-qam", "detached"]);
    let state = checkout_state(&git, root).expect("state");
    assert!(state.current.is_none() && state.detached_at.is_some());
    refused("main", "on no branch");
}

#[test]
fn line_ending_settings_of_the_machine_do_not_make_a_checkout_dirty() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    init_repo_with_commit(root);
    // Git for Windows sets `core.autocrlf` in the system config, which the user's git reads.
    let theirs = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .current_dir(root)
            .output()
            .expect("git");
        assert!(out.status.success());
        out.stdout
    };
    let readme = root.join("README.md");
    std::fs::remove_file(&readme).expect("remove");
    theirs(&["checkout", "-q", "README.md"]);
    // Same content with a new time, so git has to read the file again.
    let content = std::fs::read(&readme).expect("read");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&readme, content).expect("write");
    let changed = theirs(&["status", "--porcelain", "--untracked-files=no"]);
    let git = find_git(None, root).expect("find git");
    let state = checkout_state(&git, root).expect("state");
    assert_eq!(state.dirty, !changed.is_empty());
}

#[test]
fn switch_refuses_files_that_git_could_not_write_completely() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("origin");
    std::fs::create_dir(&root).expect("dir");
    init_repo_with_commit(&root);
    run_git(&root, &["branch", "-M", "main"]);
    run_git(&root, &["config", "uploadpack.allowFilter", "true"]);
    run_git(&root, &["switch", "-q", "-c", "filtered"]);
    std::fs::write(root.join(".gitattributes"), "*.bin filter=lfs\n").expect("write");
    std::fs::write(root.join("a.bin"), "stored form\n").expect("write");
    run_git(&root, &["add", "."]);
    run_git(&root, &["commit", "-qm", "filtered"]);
    run_git(&root, &["switch", "-q", "main"]);
    run_git(&root, &["switch", "-q", "-c", "topic"]);
    run_git(&root, &["rm", "-q", "README.md"]);
    std::fs::write(root.join("new.txt"), "new\n").expect("write");
    run_git(&root, &["add", "."]);
    run_git(&root, &["commit", "-qm", "topic"]);
    run_git(&root, &["switch", "-q", "main"]);
    let git = find_git(None, &root).expect("find git");

    // Only the target branch says that the file is filtered.
    let err = switch_branch(&git, &root, "filtered").expect_err("filtered");
    assert!(err.to_string().contains("a.bin"), "{err}");
    assert!(!root.join("a.bin").exists());

    // In a partial clone, git deletes README.md before it misses new.txt.
    let url = format!("file:///{}", root.to_string_lossy().replace('\\', "/"));
    run_git(
        dir.path(),
        &["clone", "-q", "--filter=blob:none", &url, "clone"],
    );
    let clone = dir.path().join("clone");
    run_git(&clone, &["branch", "-q", "topic", "origin/topic"]);
    let err = switch_branch(&git, &clone, "topic").expect_err("missing");
    assert!(err.to_string().contains("does not have all files"), "{err}");
    assert!(clone.join("README.md").is_file());
}
