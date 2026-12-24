use std::path::Path;
use std::process::Command;
use tempfile::TempDir;
use zeal_workspace::{WorkspaceError, WorktreeManager, find_git};

fn init_repo_with_commit(dir: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@localhost")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@localhost")
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    std::fs::write(dir.join("README.md"), "hello\n").expect("write README");
    run(&["add", "README.md"]);
    run(&["commit", "-m", "initial"]);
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

    mgr.remove("wt-alpha", true).expect("remove worktree");
    assert!(!info.path.exists());
    assert!(mgr.list().expect("list after remove").is_empty());

    // Branch must also be deleted.
    let branch_check = Command::new("git")
        .current_dir(dir.path())
        .args(["branch", "--list", "zeal/sess1/wt-alpha"])
        .output()
        .expect("git branch");
    assert!(
        String::from_utf8_lossy(&branch_check.stdout)
            .trim()
            .is_empty(),
        "branch should be deleted after remove"
    );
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
fn prune_orphans_cleans_manually_deleted_worktree() {
    let dir = TempDir::new().expect("tempdir");
    init_repo_with_commit(dir.path());
    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git, dir.path().to_path_buf()).expect("WorktreeManager");

    let info = mgr.create("sess2", "wt-orphan").expect("create");
    assert!(info.path.exists());
    std::fs::remove_dir_all(&info.path).expect("manually delete worktree dir");

    let pruned = mgr.prune_orphans().expect("prune");
    assert!(
        pruned >= 1,
        "expected at least 1 pruned orphan, got {pruned}"
    );

    let list_out = Command::new("git")
        .current_dir(dir.path())
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("git worktree list");
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(
        !stdout.contains("wt-orphan"),
        "orphan still listed:\n{stdout}"
    );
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

    mgr.remove("wt-stale", true)
        .expect("force remove prunable worktree must succeed");

    let branch_check = Command::new("git")
        .current_dir(dir.path())
        .args(["branch", "--list", "zeal/sess4/wt-stale"])
        .output()
        .expect("git branch");
    assert!(
        String::from_utf8_lossy(&branch_check.stdout)
            .trim()
            .is_empty(),
        "branch should be deleted after force remove of prunable worktree"
    );

    let wt_list = Command::new("git")
        .current_dir(dir.path())
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("git worktree list");
    assert!(
        !String::from_utf8_lossy(&wt_list.stdout).contains("wt-stale"),
        "stale worktree metadata should be pruned"
    );
}
