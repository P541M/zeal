//! Tests for isolated Git diff views and GitHub origin parsing.

use std::path::PathBuf;
use tempfile::TempDir;
use zeal_workspace::{
    GitView, diff_stat, find_git, git_view, github_origin, matches_protected_glob,
};

#[path = "support/git.rs"]
mod git_support;
use git_support::run_git;

struct TestRepo {
    _dir: TempDir,
    root: PathBuf,
    marker: PathBuf,
}

impl TestRepo {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).expect("mkdir");
        run_git(&root, &["init", "-q", "-b", "main"]);
        run_git(&root, &["config", "core.autocrlf", "false"]);
        let marker = dir.path().join("ran");
        Self {
            _dir: dir,
            root,
            marker,
        }
    }

    fn marker_command(&self) -> String {
        format!(
            "echo ran >> '{}'",
            self.marker.to_string_lossy().replace('\\', "/")
        )
    }

    fn assert_nothing_ran(&self, step: &str) {
        assert!(!self.marker.exists(), "{step} ran a repository program");
    }
}

#[test]
fn each_view_shows_its_changes() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("a.txt"), "line1\n").expect("write");
    run_git(&repo.root, &["add", "a.txt"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);

    // Second commit for Commit view.
    std::fs::write(repo.root.join("a.txt"), "line1\nline2\n").expect("write");
    run_git(&repo.root, &["add", "a.txt"]);
    run_git(&repo.root, &["commit", "-qm", "second"]);
    let second_sha = run_git(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    // Staged change.
    std::fs::write(repo.root.join("staged.txt"), "staged-content\n").expect("write");
    run_git(&repo.root, &["add", "staged.txt"]);

    // Unstaged tracked change + untracked file.
    std::fs::write(repo.root.join("a.txt"), "line1\nline2\nworking-change\n").expect("write");
    std::fs::write(repo.root.join("untracked.txt"), "brand-new\n").expect("write");

    let git = find_git(None, &repo.root).expect("git");

    let wt = git_view(&git, &repo.root, &GitView::WorkingTree, &|_| false, 24_000)
        .expect("working tree");
    assert!(wt.contains("working-change"), "wt diff: {wt}");
    assert!(
        wt.contains("staged-content"),
        "wt includes staged vs HEAD: {wt}"
    );
    assert!(wt.contains("untracked.txt"), "wt lists untracked: {wt}");

    let staged = git_view(&git, &repo.root, &GitView::Staged, &|_| false, 24_000).expect("staged");
    assert!(staged.contains("staged-content"), "staged diff: {staged}");
    assert!(
        !staged.contains("working-change"),
        "staged must not include unstaged change: {staged}"
    );

    let commit = git_view(
        &git,
        &repo.root,
        &GitView::Commit(second_sha[..12].to_string()),
        &|_| false,
        24_000,
    )
    .expect("commit");
    assert!(commit.contains("+line2"), "commit diff: {commit}");
    assert!(!commit.contains("working-change"), "commit diff: {commit}");
}

#[test]
fn branch_uses_the_merge_base() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("base.txt"), "v1\n").expect("write");
    run_git(&repo.root, &["add", "base.txt"]);
    run_git(&repo.root, &["commit", "-qm", "base"]);

    // Branch off main.
    run_git(&repo.root, &["checkout", "-qb", "feature"]);
    std::fs::write(repo.root.join("feat.txt"), "feature-only\n").expect("write");
    run_git(&repo.root, &["add", "feat.txt"]);
    run_git(&repo.root, &["commit", "-qm", "feature commit"]);

    // Advance main independently so HEAD..main diverges.
    run_git(&repo.root, &["checkout", "-q", "main"]);
    std::fs::write(repo.root.join("main_only.txt"), "main-advance\n").expect("write");
    run_git(&repo.root, &["add", "main_only.txt"]);
    run_git(&repo.root, &["commit", "-qm", "main advance"]);

    run_git(&repo.root, &["checkout", "-q", "feature"]);

    let git = find_git(None, &repo.root).expect("git");
    let diff =
        git_view(&git, &repo.root, &GitView::Branch, &|_| false, 24_000).expect("branch diff");
    assert!(diff.contains("feature-only"), "branch diff: {diff}");
    assert!(
        !diff.contains("main-advance") && !diff.contains("main_only.txt"),
        "branch diff must use merge-base, not tip of main: {diff}"
    );
}

#[test]
fn first_commit_works() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("hello.rs"), "fn main() {}\n").expect("write");
    run_git(&repo.root, &["add", "hello.rs"]);
    run_git(&repo.root, &["commit", "-qm", "root commit"]);
    let sha = run_git(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    let git = find_git(None, &repo.root).expect("git");
    let diff = git_view(&git, &repo.root, &GitView::Commit(sha), &|_| false, 24_000)
        .expect("first commit diff");
    assert!(diff.contains("hello.rs"), "diff: {diff}");
    assert!(diff.contains("+fn main() {}"), "diff: {diff}");
}

#[test]
fn excluded_files_never_appear() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("visible.txt"), "v1\n").expect("write");
    std::fs::write(repo.root.join(".env"), "ENV_COMMITTED=secret1\n").expect("write");
    std::fs::write(repo.root.join("vault.secret"), "GLOB_COMMITTED=secret2\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);

    // Commit changes to all three.
    std::fs::write(repo.root.join("visible.txt"), "v2\n").expect("write");
    std::fs::write(repo.root.join(".env"), "ENV_COMMITTED=secret1_v2\n").expect("write");
    std::fs::write(
        repo.root.join("vault.secret"),
        "GLOB_COMMITTED=secret2_v2\n",
    )
    .expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "second"]);
    let sha = run_git(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    // Stage changes to all three.
    std::fs::write(repo.root.join("visible.txt"), "v3\n").expect("write");
    std::fs::write(repo.root.join(".env"), "ENV_STAGED=secret3\n").expect("write");
    std::fs::write(repo.root.join("vault.secret"), "GLOB_STAGED=secret4\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);

    // Working tree changes + untracked secret.
    std::fs::write(repo.root.join("visible.txt"), "v4\n").expect("write");
    std::fs::write(repo.root.join(".env"), "ENV_WT=secret5\n").expect("write");
    std::fs::write(repo.root.join("vault.secret"), "GLOB_WT=secret6\n").expect("write");
    std::fs::write(repo.root.join("extra.secret"), "UNTRACKED_SECRET\n").expect("write");
    std::fs::write(repo.root.join(".env.local"), "UNTRACKED_ENV\n").expect("write");

    let git = find_git(None, &repo.root).expect("git");
    let exclude = |rel: &str| matches_protected_glob("*.secret", rel);

    for view in [GitView::WorkingTree, GitView::Staged, GitView::Commit(sha)] {
        let out = git_view(&git, &repo.root, &view, &exclude, 24_000).expect("git_view");
        assert!(
            out.contains("visible.txt"),
            "view {view:?} missing visible: {out}"
        );
        for forbidden in [
            ".env",
            ".env.local",
            "vault.secret",
            "extra.secret",
            "ENV_COMMITTED",
            "ENV_STAGED",
            "ENV_WT",
            "GLOB_COMMITTED",
            "GLOB_STAGED",
            "GLOB_WT",
            "UNTRACKED_SECRET",
            "UNTRACKED_ENV",
        ] {
            assert!(
                !out.contains(forbidden),
                "view {view:?} leaked '{forbidden}': {out}"
            );
        }
    }
}

#[test]
fn repository_programs_do_not_run() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join(".gitattributes"), "*.txt diff=evil\n").expect("write");
    std::fs::write(repo.root.join("a.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);

    let cmd = repo.marker_command();
    run_git(&repo.root, &["config", "diff.external", &cmd]);
    run_git(&repo.root, &["config", "diff.evil.textconv", &cmd]);
    run_git(&repo.root, &["config", "core.fsmonitor", &cmd]);

    std::fs::write(repo.root.join("a.txt"), "two\n").expect("write");
    run_git(&repo.root, &["add", "a.txt"]);
    std::fs::write(repo.root.join("a.txt"), "three\n").expect("write");
    let sha = run_git(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    let git = find_git(None, &repo.root).expect("git");
    let wt = git_view(&git, &repo.root, &GitView::WorkingTree, &|_| false, 24_000).expect("wt");
    assert!(wt.contains("+three"), "wt: {wt}");
    repo.assert_nothing_ran("WorkingTree");

    let staged = git_view(&git, &repo.root, &GitView::Staged, &|_| false, 24_000).expect("staged");
    assert!(staged.contains("+two"), "staged: {staged}");
    repo.assert_nothing_ran("Staged");

    let commit =
        git_view(&git, &repo.root, &GitView::Commit(sha), &|_| false, 24_000).expect("commit");
    assert!(commit.contains("+one"), "commit: {commit}");
    repo.assert_nothing_ran("Commit");
}

#[test]
fn commit_argument_cannot_be_an_option() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("a.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "a.txt"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);

    let git = find_git(None, &repo.root).expect("git");
    for bad in [
        "--output=x",
        "HEAD",
        "../x",
        "abc",
        "gggg",
        &"a".repeat(41),
        "",
    ] {
        let res = git_view(
            &git,
            &repo.root,
            &GitView::Commit(bad.to_string()),
            &|_| false,
            24_000,
        );
        assert!(res.is_err(), "expected '{bad}' to be rejected, got {res:?}");
    }
}

#[test]
fn origin_gives_owner_and_name_only() {
    let repo = TestRepo::new();
    let git = find_git(None, &repo.root).expect("git");

    // None when no origin remote exists.
    assert_eq!(github_origin(&git, &repo.root).expect("no origin"), None);

    // HTTPS with embedded password: returns only owner and name.
    run_git(
        &repo.root,
        &[
            "remote",
            "add",
            "origin",
            "https://user:supersecretpass@github.com/octo-org/zeal.rs.git",
        ],
    );
    assert_eq!(
        github_origin(&git, &repo.root).expect("https origin"),
        Some(("octo-org".to_string(), "zeal.rs".to_string()))
    );

    // SSH SCP-style.
    run_git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:My_Org/my-repo.git",
        ],
    );
    assert_eq!(
        github_origin(&git, &repo.root).expect("ssh origin"),
        Some(("My_Org".to_string(), "my-repo".to_string()))
    );

    // SSH URL style.
    run_git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@github.com/org2/repo2",
        ],
    );
    assert_eq!(
        github_origin(&git, &repo.root).expect("ssh url origin"),
        Some(("org2".to_string(), "repo2".to_string()))
    );

    // Another host -> None.
    run_git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://gitlab.com/octo-org/zeal.git",
        ],
    );
    assert_eq!(github_origin(&git, &repo.root).expect("gitlab"), None);

    // Lookalike host -> None.
    run_git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com.evil.example/octo-org/zeal.git",
        ],
    );
    assert_eq!(github_origin(&git, &repo.root).expect("lookalike"), None);
}

#[test]
fn a_file_replaced_by_a_folder_does_not_show_excluded_files() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("conf"), "old\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);

    std::fs::remove_file(repo.root.join("conf")).expect("remove");
    std::fs::create_dir(repo.root.join("conf")).expect("mkdir");
    std::fs::write(repo.root.join("conf/.env"), "FOLDER_SECRET=1\n").expect("write");
    std::fs::write(repo.root.join("conf/open.txt"), "visible\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);

    let git = find_git(None, &repo.root).expect("git");
    let check = |view: GitView| {
        let out = git_view(&git, &repo.root, &view, &|_| false, 24_000).expect("git_view");
        assert!(!out.contains("FOLDER_SECRET"), "{view:?} leaked: {out}");
        assert!(out.contains("conf/open.txt"), "{view:?}: {out}");
    };
    check(GitView::WorkingTree);
    check(GitView::Staged);

    run_git(&repo.root, &["commit", "-qm", "second"]);
    let sha = run_git(&repo.root, &["rev-parse", "HEAD"]);
    check(GitView::Commit(sha.trim().to_string()));
}

#[test]
fn a_work_tree_outside_the_workspace_is_ignored() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("a.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);

    let elsewhere = TempDir::new().expect("elsewhere");
    std::fs::write(elsewhere.path().join("a.txt"), "OUTSIDE_CONTENT\n").expect("write");
    std::fs::write(elsewhere.path().join("OUTSIDE_NAME"), "x\n").expect("write");
    let target = elsewhere.path().to_string_lossy().replace('\\', "/");
    run_git(&repo.root, &["config", "core.worktree", &target]);

    let git = find_git(None, &repo.root).expect("git");
    std::fs::write(repo.root.join("a.txt"), "two\n").expect("write");
    let out = git_view(&git, &repo.root, &GitView::WorkingTree, &|_| false, 24_000).expect("view");
    assert!(out.contains("+two"), "{out}");
    assert!(!out.contains("OUTSIDE"), "{out}");
    let stat = diff_stat(&git, &repo.root).expect("stat");
    assert!(stat.contains("a.txt | 2 +-"), "{stat}");
    assert!(!stat.contains("OUTSIDE"), "{stat}");

    // Git would fail if it still looked this folder up.
    run_git(
        &repo.root,
        &["config", "core.worktree", &format!("{target}/gone")],
    );
    let out = git_view(&git, &repo.root, &GitView::WorkingTree, &|_| false, 24_000).expect("view");
    assert!(out.contains("+two"), "{out}");
}

#[test]
fn a_linked_work_tree_shows_its_own_changes() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("a.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);
    let linked = repo.root.with_file_name("linked");
    let linked_arg = linked.to_string_lossy().into_owned();
    run_git(&repo.root, &["worktree", "add", "-q", &linked_arg]);
    std::fs::write(linked.join("a.txt"), "linked change\n").expect("write");

    let git = find_git(None, &linked).expect("git");
    let out = git_view(&git, &linked, &GitView::WorkingTree, &|_| false, 24_000).expect("view");
    assert!(out.contains("+linked change"), "{out}");
}

#[test]
fn a_broken_repository_does_not_fall_back_to_the_one_above() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("above.txt"), "ABOVE_CONTENT\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);
    let url = "https://github.com/above/repo.git";
    run_git(&repo.root, &["remote", "add", "origin", url]);
    let inner = repo.root.join("inner");
    std::fs::create_dir_all(inner.join(".git")).expect("mkdir");
    std::fs::write(inner.join(".git/HEAD"), "not a repository\n").expect("write");

    let git = find_git(None, &inner).expect("git");
    // On Windows, the second form starts with `\\?\`.
    for root in [inner.clone(), inner.canonicalize().expect("canonicalize")] {
        let out = git_view(&git, &root, &GitView::WorkingTree, &|_| false, 24_000);
        assert!(out.is_err(), "{out:?}");
        assert_eq!(github_origin(&git, &root).ok().flatten(), None);
    }
}

#[test]
fn a_folder_without_a_repository_is_an_error() {
    let dir = TempDir::new().expect("dir");
    let git = find_git(None, dir.path()).expect("git");
    let out = git_view(&git, dir.path(), &GitView::WorkingTree, &|_| false, 24_000);
    assert!(out.is_err(), "{out:?}");
}

#[test]
fn a_folder_inside_the_work_tree_is_a_valid_root() {
    let repo = TestRepo::new();
    std::fs::create_dir(repo.root.join("sub")).expect("mkdir");
    std::fs::write(repo.root.join("sub/a.txt"), "one\n").expect("write");
    std::fs::write(repo.root.join("top.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);
    std::fs::write(repo.root.join("sub/a.txt"), "two\n").expect("write");
    std::fs::write(repo.root.join("top.txt"), "two\n").expect("write");

    let sub = repo.root.join("sub");
    let git = find_git(None, &sub).expect("git");
    let out = git_view(&git, &sub, &GitView::WorkingTree, &|_| false, 24_000).expect("view");
    assert!(out.contains("a.txt") && !out.contains("top.txt"), "{out}");
}

#[test]
fn colour_settings_do_not_hide_secrets_from_redaction() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("a.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);
    run_git(&repo.root, &["config", "color.ui", "always"]);
    let token = format!("ghp_{}", "a1B2".repeat(9));
    std::fs::write(repo.root.join("a.txt"), format!("{token}\n")).expect("write");

    let git = find_git(None, &repo.root).expect("git");
    let out = git_view(&git, &repo.root, &GitView::WorkingTree, &|_| false, 24_000).expect("view");
    assert!(!out.contains('\u{1b}'), "{out:?}");
    assert!(!out.contains("a1B2"), "{out:?}");
}

/// A made-up private key whose lines all contain `KeyBody`.
fn key_lines() -> Vec<String> {
    let mut lines = vec!["-----BEGIN PRIVATE KEY-----".to_string()];
    lines.extend((10..34).map(|n| format!("KeyBody{n}{}", "Ab3/".repeat(14))[..64].to_string()));
    lines.push("KeyBodyLastShortLine1234567890==".to_string());
    lines.push("-----END PRIVATE KEY-----".to_string());
    lines
}

#[test]
fn parts_of_a_private_key_in_a_diff_are_redacted() {
    let repo = TestRepo::new();
    let mut original = vec!["intro".to_string()];
    original.extend(key_lines());
    original.extend((0..14).map(|n| format!("  tail{n}")));
    std::fs::write(repo.root.join("notes.txt"), original.join("\n")).expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);
    let git = find_git(None, &repo.root).expect("git");

    for context in ["0", "3"] {
        run_git(&repo.root, &["config", "diff.context", context]);
        // Which line changes: inside the key, just before its end, and after it.
        for (index, shows) in [
            (14, None),
            (24, None),
            (29, Some("tail1")),
            (38, Some("tail10")),
        ] {
            let mut lines = original.clone();
            lines[index] = if index < 26 {
                format!("KeyBodyNew{}", "Zz9+".repeat(14))[..64].to_string()
            } else {
                "  changed".to_string()
            };
            std::fs::write(repo.root.join("notes.txt"), lines.join("\n")).expect("write");

            let out = git_view(&git, &repo.root, &GitView::WorkingTree, &|_| false, 24_000)
                .expect("view");
            assert!(out.contains("notes.txt"), "line {index}: {out}");
            assert!(!out.contains("KeyBody"), "line {index}: {out}");
            if let Some(text) = shows {
                assert!(out.contains(text), "line {index}: {out}");
            }
        }
    }
}

#[test]
fn a_huge_diff_is_cut() {
    let repo = TestRepo::new();
    std::fs::write(repo.root.join("a.txt"), "one\n").expect("write");
    run_git(&repo.root, &["add", "-A"]);
    run_git(&repo.root, &["commit", "-qm", "initial"]);
    std::fs::write(repo.root.join("a.txt"), "some text\n".repeat(400_000)).expect("write");

    let git = find_git(None, &repo.root).expect("git");
    let out = git_view(&git, &repo.root, &GitView::WorkingTree, &|_| false, 1_000).expect("view");
    assert!(out.len() < 1_100, "{}", out.len());
    assert!(out.contains("+some text"), "{out}");
    assert!(
        out.ends_with("[truncated: diff exceeded 1000 bytes]"),
        "{out}"
    );
}
