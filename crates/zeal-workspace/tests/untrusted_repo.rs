//! Git settings of a repository must never make Zeal run a program they name.

use std::path::{Path, PathBuf};
use tempfile::TempDir;
use zeal_workspace::{
    WorkspaceFileDiffStatus, WorktreeManager, compare_summary, compute_worktree_diff, find_git,
    resolve_comparison,
};

#[path = "support/git.rs"]
mod git_support;
use git_support::run_git;

struct Repo {
    _dir: TempDir,
    root: PathBuf,
    marker: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).expect("mkdir");
        run_git(&root, &["init", "-q"]);
        run_git(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join(".gitattributes"), "*.txt filter=evil=x\n").expect("write");
        std::fs::write(root.join("a.txt"), "one\n").expect("write");
        run_git(&root, &["add", "-A"]);
        run_git(&root, &["commit", "-qm", "initial"]);
        let marker = dir.path().join("ran");
        Self {
            _dir: dir,
            root,
            marker,
        }
    }

    /// A shell command that leaves a trace if anything runs it.
    fn command(&self) -> String {
        format!(
            "echo ran >> '{}'; cat",
            self.marker.to_string_lossy().replace('\\', "/")
        )
    }

    fn manager(&self) -> WorktreeManager {
        let git = find_git(None, &self.root).expect("git");
        WorktreeManager::new(git, self.root.clone()).expect("manager")
    }

    fn assert_nothing_ran(&self, step: &str) {
        assert!(!self.marker.exists(), "{step} ran a program of the repo");
    }
}

fn set_filter(dir: &Path, scope: &[&str], command: &str) {
    for key in ["clean", "smudge", "process"] {
        let mut args = vec!["config"];
        args.extend(scope);
        let name = format!("filter.evil=x.{key}");
        args.extend([name.as_str(), command]);
        run_git(dir, &args);
    }
    let mut args = vec!["config"];
    args.extend(scope);
    args.extend(["filter.evil=x.required", "true"]);
    run_git(dir, &args);
}

#[test]
fn filters_in_the_repository_config_never_run() {
    let repo = Repo::new();
    let base_branch = run_git(&repo.root, &["symbolic-ref", "--short", "HEAD"])
        .trim()
        .to_string();
    run_git(&repo.root, &["checkout", "-qb", "feat"]);
    std::fs::write(repo.root.join("a.txt"), "branch-edit\n").expect("write");
    run_git(&repo.root, &["add", "a.txt"]);
    run_git(&repo.root, &["commit", "-qm", "feat edit"]);
    run_git(&repo.root, &["checkout", "-q", &base_branch]);

    set_filter(&repo.root, &[], &repo.command());
    let mgr = repo.manager();

    let wt = mgr.create("sess", "wt").expect("create");
    repo.assert_nothing_ran("create");
    assert_eq!(
        std::fs::read_to_string(wt.path.join("a.txt")).expect("read"),
        "one\n"
    );

    std::fs::write(wt.path.join("a.txt"), "two\n").expect("write");
    let git = find_git(None, &repo.root).expect("git");
    let files = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    assert_eq!(files.len(), 1);
    repo.assert_nothing_ran("diff");

    let revs = resolve_comparison(
        &git,
        &repo.root,
        Some("refs/heads/feat"),
        &format!("refs/heads/{base_branch}"),
    )
    .expect("resolve");
    let summary = compare_summary(&git, &repo.root, &revs, &[]).expect("compare_summary");
    assert_eq!(summary.files.len(), 1);
    repo.assert_nothing_ran("compare_summary");

    std::fs::write(wt.path.join("a.txt"), "one\n").expect("write");
    mgr.remove("wt", &wt.path, false).expect("remove");
    repo.assert_nothing_ran("remove");
}

#[test]
fn filters_that_apply_only_to_the_new_worktree_never_run() {
    for condition in ["gitdir:**/worktrees/**", "onbranch:zeal/**"] {
        let repo = Repo::new();
        let extra = repo.root.join(".git").join("extra");
        run_git(&repo.root, &["config", "-f", ".git/extra", "a.b", "c"]);
        set_filter(&repo.root, &["-f", ".git/extra"], &repo.command());
        let key = format!("includeIf.{condition}.path");
        let path = extra.to_string_lossy().replace('\\', "/");
        run_git(&repo.root, &["config", &key, &path]);

        let wt = repo.manager().create("sess", "wt").expect("create");
        repo.assert_nothing_ran(condition);
        assert_eq!(
            std::fs::read_to_string(wt.path.join("a.txt")).expect("read"),
            "one\n"
        );
    }
}

#[test]
fn filters_in_the_config_of_one_worktree_never_run() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let wt = mgr.create("sess", "wt").expect("create");
    run_git(&repo.root, &["config", "extensions.worktreeConfig", "true"]);
    set_filter(&wt.path, &["--worktree"], &repo.command());

    std::fs::write(wt.path.join("a.txt"), "two\n").expect("write");
    let git = find_git(None, &repo.root).expect("git");
    compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    repo.assert_nothing_ran("diff");

    std::fs::write(wt.path.join("a.txt"), "one\n").expect("write");
    mgr.remove("wt", &wt.path, false).expect("remove");
    repo.assert_nothing_ran("remove");
}

/// Newer versions of git take hooks from the settings too; older ones ignore them.
#[test]
fn hooks_in_the_repository_config_never_run() {
    let repo = Repo::new();
    run_git(
        &repo.root,
        &["config", "hook.evil=x.command", &repo.command()],
    );
    for event in [
        "post-checkout",
        "post-index-change",
        "reference-transaction",
    ] {
        run_git(&repo.root, &["config", "--add", "hook.evil=x.event", event]);
    }
    let mgr = repo.manager();
    let wt = mgr.create("sess", "wt").expect("create");
    std::fs::write(wt.path.join("a.txt"), "two\n").expect("write");
    let git = find_git(None, &repo.root).expect("git");
    compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    mgr.remove("wt", &wt.path, true).expect("remove");
    repo.assert_nothing_ran("worktree commands");
}

#[test]
fn a_diff_does_not_read_the_config_of_submodules() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let wt = mgr.create("sess", "wt").expect("create");
    let sub = wt.path.join("sub");
    std::fs::create_dir(&sub).expect("mkdir");
    run_git(&sub, &["init", "-q"]);
    std::fs::write(sub.join(".gitattributes"), "*.txt filter=evil=x\n").expect("write");
    std::fs::write(sub.join("b.txt"), "one\n").expect("write");
    run_git(&sub, &["add", "-A"]);
    run_git(&sub, &["commit", "-qm", "sub"]);
    run_git(&wt.path, &["add", "sub"]);
    set_filter(&sub, &[], &repo.command());
    std::fs::write(sub.join("b.txt"), "two\n").expect("write");

    let git = find_git(None, &repo.root).expect("git");
    let _ = compute_worktree_diff(&git, &wt.path, &wt.base_oid);
    repo.assert_nothing_ran("diff");
}

#[test]
fn a_missing_object_is_never_fetched() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let wt = mgr.create("sess", "wt").expect("create");
    std::fs::write(wt.path.join("a.txt"), "two\n").expect("write");

    let blob = run_git(&repo.root, &["rev-parse", "HEAD:a.txt"]);
    let (dir, file) = blob.trim().split_at(2);
    let object = repo.root.join(".git/objects").join(dir).join(file);
    let mut permissions = std::fs::metadata(&object).expect("object").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&object, permissions).expect("permissions");
    std::fs::remove_file(&object).expect("remove object");

    let script = repo.root.parent().expect("parent").join("fetch.sh");
    std::fs::write(&script, repo.command()).expect("write");
    let url = format!("ext::sh {}", script.to_string_lossy().replace('\\', "/"));
    for (key, value) in [
        ("core.repositoryFormatVersion", "1"),
        ("extensions.partialClone", "origin"),
        ("remote.origin.promisor", "true"),
        ("remote.origin.url", url.as_str()),
        ("protocol.ext.allow", "always"),
    ] {
        run_git(&repo.root, &["config", key, value]);
    }

    let git = find_git(None, &repo.root).expect("git");
    let _ = compute_worktree_diff(&git, &wt.path, &wt.base_oid);
    repo.assert_nothing_ran("diff");
}

/// Filters such as Git LFS read further settings from the repository, and these can name
/// programs too. The home directory of a process holds the user's own settings, so the
/// check runs in a process of its own.
#[test]
fn filters_of_the_user_never_run() {
    let home = TempDir::new().expect("home");
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "with_filters_of_the_user", "--ignored"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .output()
        .expect("run the check");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "started by filters_of_the_user_never_run with a home directory of its own"]
fn with_filters_of_the_user() {
    let home = PathBuf::from(std::env::var_os("HOME").expect("home"));
    let repo = Repo::new();
    let config = home.join(".gitconfig");
    let config = config.to_string_lossy();
    set_filter(&repo.root, &["-f", &config], &repo.command());

    let mgr = repo.manager();
    let wt = mgr.create("sess", "wt").expect("create");
    repo.assert_nothing_ran("create");
    std::fs::write(wt.path.join("a.txt"), "two\n").expect("write");
    let git = find_git(None, &repo.root).expect("git");
    compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    repo.assert_nothing_ran("diff");
    mgr.remove("wt", &wt.path, true).expect("remove");
    repo.assert_nothing_ran("remove");
}

#[test]
fn a_file_in_place_of_a_submodule_shows_no_commit() {
    let repo = Repo::new();
    std::fs::write(repo.root.join(".gitattributes"), "*.txt diff=evil\n").expect("write");
    std::fs::write(repo.root.join("a.txt"), "two\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "attributes"]);
    // The link names a commit of this repository, so that git can find it.
    let commit = run_git(&repo.root, &["rev-parse", "HEAD"]);
    let entry = format!("160000,{},sub", commit.trim());
    run_git(
        &repo.root,
        &["update-index", "--add", "--cacheinfo", &entry],
    );
    run_git(&repo.root, &["commit", "-qm", "link"]);
    run_git(
        &repo.root,
        &["config", "diff.evil.textconv", &repo.command()],
    );
    let wt = repo.manager().create("sess", "wt").expect("create");
    let sub = wt.path.join("sub");
    if sub.exists() {
        std::fs::remove_dir(&sub).expect("remove the empty directory");
    }
    std::fs::write(&sub, "now a file\n").expect("write");
    run_git(&wt.path, &["add", "sub"]);

    let git = find_git(None, &repo.root).expect("git");
    let files = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    repo.assert_nothing_ran("diff");
    let file = files.iter().find(|f| f.path == "sub").expect("sub");
    let lines: Vec<&str> = file
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.content.as_str())
        .collect();
    assert_eq!(lines, ["now a file"]);
}

#[test]
fn directories_do_not_hide_the_other_changes() {
    let repo = Repo::new();
    std::fs::write(repo.root.join("b.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "second"]);
    let wt = repo.manager().create("sess", "wt").expect("create");
    std::fs::remove_file(wt.path.join("a.txt")).expect("remove");
    std::fs::create_dir(wt.path.join("a.txt")).expect("mkdir");
    std::fs::write(wt.path.join("b.txt"), "two\n").expect("write");
    let nested = wt.path.join("nested");
    std::fs::create_dir(&nested).expect("mkdir");
    run_git(&nested, &["init", "-q"]);
    std::fs::write(nested.join("c.txt"), "three\n").expect("write");
    run_git(&nested, &["add", "-A"]);
    run_git(&nested, &["commit", "-qm", "nested"]);

    let git = find_git(None, &repo.root).expect("git");
    let files = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    let changes: Vec<_> = files.iter().map(|f| (f.path.as_str(), f.status)).collect();
    assert_eq!(
        changes,
        [
            ("a.txt", WorkspaceFileDiffStatus::Deleted),
            ("b.txt", WorkspaceFileDiffStatus::Modified),
        ]
    );
}
