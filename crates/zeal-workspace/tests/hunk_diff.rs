use std::collections::HashSet;
use std::path::Path;
use tempfile::TempDir;
use zeal_workspace::{
    ComparedRevisions, ReviewFileKind, ReviewUnavailableReason, WorkspaceDiffHunk,
    WorkspaceDiffLine, WorkspaceDiffLineKind, WorkspaceError, WorkspaceFileDiff,
    WorkspaceFileDiffStatus, WorktreeManager, apply_selected_hunks, branch_choices, compare_detail,
    compare_summary, compute_worktree_diff, find_git, resolve_comparison, review_changes,
    review_changes_summary, review_detail,
};

#[path = "support/git.rs"]
mod git_support;
use git_support::run_git;

fn init_repo(dir: &Path, files: &[(&str, &str)]) {
    run_git(dir, &["init"]);
    run_git(dir, &["config", "core.autocrlf", "false"]);
    for (rel, content) in files {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&p, content).expect("write");
    }
    run_git(dir, &["add", "-A"]);
    run_git(dir, &["commit", "-m", "initial"]);
}

#[test]
fn computes_two_separate_hunks_and_applies_only_selected_hunk() {
    let dir = TempDir::new().expect("tempdir");
    let orig_lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    let orig_crlf = format!("{}\r\n", orig_lines.join("\r\n")).replace("line 3\r\n", "line 3\n");
    init_repo(dir.path(), &[("notes.txt", &orig_crlf)]);

    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git.clone(), dir.path().to_path_buf()).expect("mgr");
    let wt = mgr.create("s1", "wt-crlf").expect("create");

    let mut mod_lines = orig_lines.clone();
    mod_lines[1] = "line 2 MODIFIED".to_string();
    mod_lines[24] = "line 25 MODIFIED".to_string();
    let mod_crlf = format!("{}\r\n", mod_lines.join("\r\n")).replace("line 3\r\n", "line 3\n");
    std::fs::write(wt.path.join("notes.txt"), &mod_crlf).expect("write wt");

    let diffs = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    assert_eq!(diffs.len(), 1);
    assert_eq!(diffs[0].path, "notes.txt");
    assert_eq!(diffs[0].status, WorkspaceFileDiffStatus::Modified);
    assert_eq!(diffs[0].hunks.len(), 2, "expected 2 hunks: {:?}", diffs[0]);

    let mut selected = HashSet::new();
    selected.insert(diffs[0].hunks[0].id.clone());

    let report = apply_selected_hunks(dir.path(), &wt.path, &diffs, &selected).expect("apply");
    assert_eq!(report.applied_files, vec!["notes.txt".to_string()]);
    assert_eq!(report.applied_hunks, 1);

    let result = std::fs::read_to_string(dir.path().join("notes.txt")).expect("read target");
    assert_eq!(
        result,
        orig_crlf.replace("line 2\r\n", "line 2 MODIFIED\r\n")
    );
    assert!(result.contains("line 2 MODIFIED\r\n"));
    assert!(result.contains("line 25\r\n"));
    assert!(!result.contains("line 25 MODIFIED"));
}

#[test]
fn excludes_secret_files_and_supports_added_and_deleted_files() {
    let dir = TempDir::new().expect("tempdir");
    init_repo(
        dir.path(),
        &[("old.rs", "fn old() {}\n"), ("part/a.rs", "fn a() {}\n")],
    );

    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git.clone(), dir.path().to_path_buf()).expect("mgr");
    let wt = mgr.create("s2", "wt-files").expect("create");

    std::fs::write(wt.path.join(".env.local"), "SECRET=super\n").expect("write env");
    std::fs::write(wt.path.join("new.rs"), "fn brand_new() {}\n").expect("write new");
    std::fs::remove_file(wt.path.join("old.rs")).expect("delete old");
    std::fs::remove_dir_all(wt.path.join("part")).expect("delete folder");
    std::fs::write(wt.path.join("part"), "now a file\n").expect("write part");

    let diffs = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    assert!(
        !diffs.iter().any(|d| d.path.contains(".env")),
        ".env.local must never appear in diff: {diffs:?}"
    );
    let added = diffs.iter().find(|d| d.path == "new.rs").expect("new.rs");
    assert_eq!(added.status, WorkspaceFileDiffStatus::Added);
    let deleted = diffs.iter().find(|d| d.path == "old.rs").expect("old.rs");
    assert_eq!(deleted.status, WorkspaceFileDiffStatus::Deleted);
    let inside = diffs.iter().find(|d| d.path == "part/a.rs");
    let inside = inside.expect("a file whose folder became a file");
    assert_eq!(inside.status, WorkspaceFileDiffStatus::Deleted);

    let mut selected = HashSet::new();
    selected.insert(added.hunks[0].id.clone());
    selected.insert(deleted.hunks[0].id.clone());
    let report = apply_selected_hunks(dir.path(), &wt.path, &diffs, &selected).expect("apply");
    assert_eq!(report.applied_hunks, 2);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("new.rs")).expect("read new"),
        "fn brand_new() {}\n"
    );
    assert!(!dir.path().join("old.rs").exists());

    // Direct forged secret diff must be rejected.
    let forged = vec![WorkspaceFileDiff {
        path: ".env.local".to_string(),
        status: WorkspaceFileDiffStatus::Added,
        hunks: vec![WorkspaceDiffHunk {
            id: "forged".to_string(),
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: 1,
            lines: vec![WorkspaceDiffLine {
                kind: WorkspaceDiffLineKind::Add,
                content: "LEAK=1".to_string(),
            }],
        }],
    }];
    let mut forged_sel = HashSet::new();
    forged_sel.insert("forged".to_string());
    let err = apply_selected_hunks(dir.path(), &wt.path, &forged, &forged_sel)
        .expect_err("forged secret path must be rejected");
    assert!(matches!(err, WorkspaceError::Unsupported(_)), "got {err:?}");
}

#[test]
fn rolls_back_all_files_atomically_when_second_file_conflicts() {
    let dir = TempDir::new().expect("tempdir");
    init_repo(
        dir.path(),
        &[("a.rs", "fn a() { 1 }\n"), ("b.rs", "fn b() { 1 }\n")],
    );

    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git.clone(), dir.path().to_path_buf()).expect("mgr");
    let wt = mgr.create("s3", "wt-conflict").expect("create");

    std::fs::write(wt.path.join("a.rs"), "fn a() { 2 }\n").expect("write wt a");
    std::fs::write(wt.path.join("b.rs"), "fn b() { 2 }\n").expect("write wt b");

    let diffs = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    assert_eq!(diffs.len(), 2);

    // Diverge b.rs in target_root so hunk application conflicts.
    std::fs::write(dir.path().join("b.rs"), "fn b() { DIVERGED }\n").expect("diverge b");

    let selected: HashSet<String> = diffs
        .iter()
        .flat_map(|d| d.hunks.iter().map(|h| h.id.clone()))
        .collect();
    let err = apply_selected_hunks(dir.path(), &wt.path, &diffs, &selected)
        .expect_err("expected conflict");
    assert!(matches!(err, WorkspaceError::Conflict(_)), "got {err:?}");

    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.rs")).expect("read a"),
        "fn a() { 1 }\n",
        "a.rs must remain completely untouched on conflict"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.rs")).expect("read b"),
        "fn b() { DIVERGED }\n"
    );
}

#[test]
fn excludes_control_paths_and_handles_staged_renames_cleanly() {
    let dir = TempDir::new().expect("tempdir");
    init_repo(dir.path(), &[("old_file.rs", "fn moved() {}\n")]);

    let git = find_git(None, dir.path()).expect("find git");
    let mgr = WorktreeManager::new(git.clone(), dir.path().to_path_buf()).expect("mgr");
    let wt = mgr.create("s4", "wt-control").expect("create");

    // Create repo-local executable control files in worktree.
    std::fs::create_dir_all(wt.path.join(".claude")).expect("mkdir .claude");
    std::fs::write(wt.path.join(".claude").join("settings.json"), "{}").expect("write");
    std::fs::write(wt.path.join(".mcp.json"), "{}").expect("write");

    // Stage a rename so `git status --porcelain=v1 -z` emits `R  new_file.rs\0old_file.rs\0`.
    run_git(&wt.path, &["mv", "old_file.rs", "new_file.rs"]);

    let diffs = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
    let paths: Vec<&str> = diffs.iter().map(|d| d.path.as_str()).collect();
    assert!(
        !paths
            .iter()
            .any(|p| p.contains(".claude") || p.contains(".mcp.json")),
        "control paths must be excluded: {paths:?}"
    );
    assert!(
        !paths.contains(&"_file.rs"),
        "staged rename must not slice 3 bytes off old_file.rs: {paths:?}"
    );
    assert!(
        paths.contains(&"new_file.rs"),
        "missing new_file.rs: {paths:?}"
    );
    assert!(
        paths.contains(&"old_file.rs"),
        "missing old_file.rs: {paths:?}"
    );

    // Forged control path diff must be rejected on apply.
    let forged = vec![WorkspaceFileDiff {
        path: ".mcp.json".to_string(),
        status: WorkspaceFileDiffStatus::Added,
        hunks: vec![WorkspaceDiffHunk {
            id: "forged-mcp".to_string(),
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: 1,
            lines: vec![WorkspaceDiffLine {
                kind: WorkspaceDiffLineKind::Add,
                content: "{}".to_string(),
            }],
        }],
    }];
    let mut sel = HashSet::new();
    sel.insert("forged-mcp".to_string());
    let err = apply_selected_hunks(dir.path(), &wt.path, &forged, &sel)
        .expect_err("control path apply must be rejected");
    assert!(matches!(err, WorkspaceError::Unsupported(_)), "got {err:?}");
}

#[test]
fn hunks_can_be_merged_one_after_another_but_never_twice() {
    let base: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    let primary = TempDir::new().expect("primary");
    init_repo(primary.path(), &[("a.txt", &base)]);
    let git = find_git(None, primary.path()).expect("git");
    let mgr = WorktreeManager::new(git.clone(), primary.path().to_path_buf()).expect("manager");
    let info = mgr.create("sess", "wt-twice").expect("worktree");
    // Adds two lines near the start, and one at the end.
    let edited = base.replacen("line 2\n", "line 2\nnew a\nnew b\n", 1) + "last\n";
    std::fs::write(info.path.join("a.txt"), &edited).expect("edit");

    let diffs = compute_worktree_diff(&git, &info.path, &info.base_oid).expect("diff");
    let ids: Vec<String> = diffs[0].hunks.iter().map(|h| h.id.clone()).collect();
    assert_eq!(ids.len(), 2);
    let apply = |id: &String| {
        apply_selected_hunks(
            primary.path(),
            &info.path,
            &diffs,
            &HashSet::from([id.clone()]),
        )
    };
    let merged = || {
        std::fs::read_to_string(primary.path().join("a.txt"))
            .expect("read")
            .replace("\r\n", "\n")
    };
    apply(&ids[0]).expect("first hunk");
    apply(&ids[1]).expect("second hunk, which moved");
    assert_eq!(merged(), edited);
    for id in &ids {
        assert!(apply(id).is_err(), "{id} was applied twice");
        assert_eq!(merged(), edited);
    }
    mgr.remove("wt-twice", &info.path, true)
        .expect("remove worktree");
}

#[test]
fn the_same_change_at_another_place_is_another_hunk() {
    let dir = TempDir::new().expect("tempdir");
    let block = "a\nb\nc\nold\nd\ne\nf\n";
    let gap = "gap\n".repeat(10);
    let base = format!("{block}{gap}{block}");
    init_repo(dir.path(), &[("file.txt", &base)]);
    let git = find_git(None, dir.path()).expect("git");
    let mgr = WorktreeManager::new(git.clone(), dir.path().to_path_buf()).expect("manager");
    let wt = mgr.create("sess", "wt-place").expect("worktree");
    let changed = block.replace("old", "new");
    let mut ids = Vec::new();
    for text in [
        format!("{changed}{gap}{block}"),
        format!("{block}{gap}{changed}"),
        format!("{changed}{gap}{changed}"),
    ] {
        std::fs::write(wt.path.join("file.txt"), text).expect("write");
        let diffs = compute_worktree_diff(&git, &wt.path, &wt.base_oid).expect("diff");
        ids.push(
            diffs[0]
                .hunks
                .iter()
                .map(|h| h.id.clone())
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!((ids[0].len(), ids[1].len()), (1, 1));
    assert_ne!(ids[0], ids[1]);
    // A change above it does not make a hunk look like a new one.
    assert_eq!(ids[2], [ids[0].clone(), ids[1].clone()].concat());
}

#[test]
fn local_review_boundaries() {
    let dir = TempDir::new().expect("tempdir");
    init_repo(
        dir.path(),
        &[
            ("a.rs", "fn a() { 1 }\n"),
            ("old.rs", "fn moved() {}\n"),
            ("secret_src.rs", "let x = 1;\n"),
            ("blob.bin", "placeholder\n"),
        ],
    );

    // Stage a change to a.rs, then restore working tree content back to HEAD (index-only).
    std::fs::write(dir.path().join("a.rs"), "fn a() { 2 }\n").expect("write a staged");
    run_git(dir.path(), &["add", "a.rs"]);
    std::fs::write(dir.path().join("a.rs"), "fn a() { 1 }\n").expect("restore a working");

    // Untracked file.
    std::fs::write(dir.path().join("new.rs"), "fn brand_new() {}\n").expect("write new");

    // Ordinary tracked rename.
    run_git(dir.path(), &["mv", "old.rs", "moved.rs"]);

    // Rename involving a protected path.
    run_git(dir.path(), &["mv", "secret_src.rs", ".env.renamed"]);

    // Binary file containing NUL bytes (tracked and modified so untracked stays exact).
    std::fs::write(dir.path().join("blob.bin"), [0u8, 1, 2, 3, 0, 4]).expect("write bin");

    // Best-effort symlink (may require privileges on Windows).
    let link_target = dir.path().join("new.rs");
    let link_path = dir.path().join("link.rs");
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(&link_target, &link_path);
    #[cfg(windows)]
    let _ = std::os::windows::fs::symlink_file(&link_target, &link_path);

    let index_before = run_git(dir.path(), &["ls-files", "--stage"]);

    let git = find_git(None, dir.path()).expect("find git");
    let files = review_changes(&git, dir.path(), None, &[]).expect("review_changes");

    let index_after = run_git(dir.path(), &["ls-files", "--stage"]);

    assert_eq!(
        index_after, index_before,
        "review_changes must not mutate the index"
    );

    let index_only: Vec<&str> = files
        .iter()
        .filter(|f| f.index_only)
        .map(|f| f.path.as_str())
        .collect();
    let untracked: Vec<&str> = files
        .iter()
        .filter(|f| f.untracked)
        .map(|f| f.path.as_str())
        .collect();

    assert_eq!(index_only, ["a.rs"]);
    assert_eq!(untracked, ["new.rs"]);
    assert!(
        !files.iter().any(|f| f.path == "secret_src.rs"
            || f.old_path.as_deref() == Some("secret_src.rs")
            || f.path == ".env.renamed"
            || f.old_path.as_deref() == Some(".env.renamed")),
        "both endpoints of protected rename must be absent: {files:?}"
    );

    let renamed = files
        .iter()
        .find(|f| f.path == "moved.rs")
        .expect("moved.rs");
    assert_eq!(renamed.kind, ReviewFileKind::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("old.rs"));
    assert!(!files.iter().any(|f| f.path == "old.rs"));

    let bin = files
        .iter()
        .find(|f| f.path == "blob.bin")
        .expect("blob.bin");
    assert_eq!(bin.unavailable, Some(ReviewUnavailableReason::Binary));
    assert_eq!(bin.added_lines, None);
    assert_eq!(bin.removed_lines, None);

    // Rename detail works and diffs old base blob against new working content.
    let detail = review_detail(&git, dir.path(), None, &[], "moved.rs").expect("moved detail");
    assert_eq!(detail.path, "moved.rs");
    // Index-only detail returns the staged diff.
    let a_detail = review_detail(&git, dir.path(), None, &[], "a.rs").expect("a detail");
    assert_eq!(a_detail.path, "a.rs");
    assert!(
        a_detail.hunks[0]
            .lines
            .iter()
            .any(|l| l.content.contains("{ 2 }"))
    );
    // Excluded/protected rename endpoint cannot be fetched via review_detail.
    assert!(review_detail(&git, dir.path(), None, &[], ".env.renamed").is_err());
    assert!(review_detail(&git, dir.path(), None, &[], "secret_src.rs").is_err());
}

#[test]
fn local_review_edge_cases() {
    // 1. Unborn HEAD
    let unborn_dir = TempDir::new().expect("unborn dir");
    run_git(unborn_dir.path(), &["init"]);
    std::fs::write(unborn_dir.path().join("first.rs"), "fn first() {}\n").expect("write");
    run_git(unborn_dir.path(), &["add", "first.rs"]);
    std::fs::write(unborn_dir.path().join("second.rs"), "fn second() {}\n").expect("write");
    let git = find_git(None, unborn_dir.path()).expect("find git");
    let summary = review_changes_summary(&git, unborn_dir.path(), None, &[]).expect("unborn");
    assert!(summary.unborn);
    assert_eq!(summary.base_oid, None);
    assert!(
        summary
            .files
            .iter()
            .any(|f| f.path == "first.rs" && f.kind == ReviewFileKind::Added)
    );
    assert!(
        summary
            .files
            .iter()
            .any(|f| f.path == "second.rs" && f.untracked)
    );

    // 2. Staged + unstaged edits, deleted files, invalid UTF-8, protected globs, subdirectory root
    let dir = TempDir::new().expect("repo dir");
    init_repo(
        dir.path(),
        &[
            ("sub/edit.rs", "line 1\n"),
            ("sub/del.rs", "bye\n"),
            ("sub/bad.txt", "ok\n"),
            ("sub/secret.custom", "top-secret\n"),
            ("outside.rs", "nope\n"),
        ],
    );
    std::fs::write(dir.path().join("sub/edit.rs"), "line 2\n").expect("stage");
    run_git(dir.path(), &["add", "sub/edit.rs"]);
    std::fs::write(dir.path().join("sub/edit.rs"), "line 3\n").expect("worktree");
    std::fs::remove_file(dir.path().join("sub/del.rs")).expect("delete");
    std::fs::write(dir.path().join("sub/bad.txt"), [0xffu8, 0xfe, 0xfd]).expect("bad utf8");
    std::fs::write(dir.path().join("sub/secret.custom"), "changed\n").expect("secret");
    std::fs::write(dir.path().join("outside.rs"), "changed outside\n").expect("outside");

    let protected = vec!["*.custom".to_string()];
    let sub_root = dir.path().join("sub");
    let sub_git = find_git(None, &sub_root).expect("find git");
    let files = review_changes(&sub_git, &sub_root, None, &protected).expect("sub review");
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert!(
        !paths.contains(&"outside.rs"),
        "must stay inside subdir: {paths:?}"
    );
    assert!(
        !paths.contains(&"secret.custom"),
        "must honor protected glob: {paths:?}"
    );

    let edit = files.iter().find(|f| f.path == "edit.rs").expect("edit.rs");
    assert_eq!(edit.kind, ReviewFileKind::Modified);
    assert!(!edit.index_only);
    assert_eq!((edit.added_lines, edit.removed_lines), (Some(1), Some(1)));

    let del = files.iter().find(|f| f.path == "del.rs").expect("del.rs");
    assert_eq!(del.kind, ReviewFileKind::Deleted);
    assert_eq!((del.added_lines, del.removed_lines), (Some(0), Some(1)));

    let bad = files.iter().find(|f| f.path == "bad.txt").expect("bad.txt");
    assert_eq!(
        bad.unavailable,
        Some(ReviewUnavailableReason::UnsupportedText)
    );
    assert_eq!((bad.added_lines, bad.removed_lines), (None, None));

    // 3. Merge conflict
    let conflict_dir = TempDir::new().expect("conflict dir");
    init_repo(conflict_dir.path(), &[("c.txt", "base\n")]);
    let base_branch = run_git(conflict_dir.path(), &["branch", "--show-current"])
        .trim()
        .to_string();
    run_git(conflict_dir.path(), &["checkout", "-b", "side"]);
    std::fs::write(conflict_dir.path().join("c.txt"), "side\n").expect("write side");
    run_git(conflict_dir.path(), &["add", "c.txt"]);
    run_git(conflict_dir.path(), &["commit", "-m", "side"]);
    run_git(conflict_dir.path(), &["checkout", &base_branch]);
    std::fs::write(conflict_dir.path().join("c.txt"), "main\n").expect("write main");
    run_git(conflict_dir.path(), &["add", "c.txt"]);
    run_git(conflict_dir.path(), &["commit", "-m", "main"]);
    let merge_out = std::process::Command::new("git")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "gc.auto=0",
            "merge",
            "side",
        ])
        .current_dir(conflict_dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@localhost")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@localhost")
        .output()
        .expect("merge side");
    assert!(!merge_out.status.success(), "expected merge conflict");
    let merge_text = format!(
        "{}{}",
        String::from_utf8_lossy(&merge_out.stdout),
        String::from_utf8_lossy(&merge_out.stderr)
    );
    assert!(
        merge_text.contains("CONFLICT"),
        "expected CONFLICT output, got: {merge_text}"
    );
    let c_git = find_git(None, conflict_dir.path()).expect("find git");
    let c_files = review_changes(&c_git, conflict_dir.path(), None, &[]).expect("conflict review");
    let conflicted = c_files.iter().find(|f| f.path == "c.txt").expect("c.txt");
    assert_eq!(conflicted.kind, ReviewFileKind::Conflicted);
    assert_eq!(
        conflicted.unavailable,
        Some(ReviewUnavailableReason::Conflicted)
    );
    assert_eq!(
        (conflicted.added_lines, conflicted.removed_lines),
        (None, None)
    );
}

#[test]
fn branch_comparison_uses_the_merge_base_and_changes_nothing() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("edit.txt"), "line1\nline2\n").expect("write");
    std::fs::write(root.join("rename_src.txt"), "alpha\nbeta\ngamma\n").expect("write");
    std::fs::write(root.join("delete_me.txt"), "bye1\nbye2\n").expect("write");
    std::fs::write(root.join("main_only.txt"), "base\n").expect("write");
    run_git(root, &["add", "-A"]);
    run_git(root, &["commit", "-m", "base"]);

    run_git(root, &["checkout", "-b", "feature"]);
    std::fs::write(root.join("edit.txt"), "line1\nline2-edited\nline3\n").expect("write");
    std::fs::remove_file(root.join("rename_src.txt")).expect("rm");
    std::fs::write(root.join("rename_dst.txt"), "alpha\nbeta\ngamma\ndelta\n").expect("write");
    std::fs::remove_file(root.join("delete_me.txt")).expect("rm");
    std::fs::write(root.join("blob.bin"), [0u8, 1, 2, 3, 0, 255]).expect("write bin");
    std::fs::write(root.join(".env"), "SECRET=1\n").expect("write env");
    std::fs::write(root.join("secret.key"), "private\n").expect("write protected");
    run_git(root, &["add", "-A"]);
    run_git(root, &["commit", "-m", "feature changes"]);

    // Advance main so merge-base != main tip.
    run_git(root, &["checkout", "main"]);
    std::fs::write(root.join("main_only.txt"), "base\nmain-advanced\n").expect("write");
    run_git(root, &["add", "main_only.txt"]);
    run_git(root, &["commit", "-m", "advance main"]);

    // Back on feature with an uncommitted edit.
    run_git(root, &["checkout", "feature"]);
    std::fs::write(root.join("uncommitted.txt"), "dirty\n").expect("write");
    std::fs::write(
        root.join("edit.txt"),
        "line1\nline2-edited\nline3\nuncommitted-line\n",
    )
    .expect("write");

    let head_before = run_git(root, &["rev-parse", "HEAD"]);
    let stage_before = run_git(root, &["ls-files", "--stage"]);
    let status_before = run_git(root, &["status", "--porcelain"]);
    let branches_before = run_git(root, &["for-each-ref", "refs/heads/"]);
    let index_before = std::fs::read(root.join(".git").join("index")).expect("read index");

    let git = find_git(None, root).expect("find git");
    let protected = vec!["*.key".to_string()];

    let choices = branch_choices(&git, root).expect("choices");
    assert_eq!(choices.current.as_deref(), Some("refs/heads/feature"));
    assert_eq!(choices.default_base.as_deref(), Some("refs/heads/main"));
    assert!(!choices.partial);
    assert!(choices.branches.contains(&"refs/heads/main".to_string()));
    assert!(choices.branches.contains(&"refs/heads/feature".to_string()));

    let revs = resolve_comparison(&git, root, None, "refs/heads/main").expect("resolve");
    let summary = compare_summary(&git, root, &revs, &protected).expect("summary");
    assert!(!summary.partial);
    assert!(!summary.unborn);
    assert_eq!(summary.base_oid.as_deref(), Some(revs.merge_base.as_str()));

    let paths: Vec<&str> = summary.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["blob.bin", "delete_me.txt", "edit.txt", "rename_dst.txt"]
    );

    let renamed = summary
        .files
        .iter()
        .find(|f| f.path == "rename_dst.txt")
        .expect("renamed");
    assert_eq!(renamed.kind, ReviewFileKind::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("rename_src.txt"));

    let bin = summary
        .files
        .iter()
        .find(|f| f.path == "blob.bin")
        .expect("bin");
    assert_eq!(bin.unavailable, Some(ReviewUnavailableReason::Binary));

    // For every text file, summary counts equal the counted lines of its detail,
    // and the uncommitted edit is absent from branch detail.
    for file in &summary.files {
        if file.unavailable.is_some() {
            continue;
        }
        let (detail, old_path) =
            compare_detail(&git, root, &revs, &protected, &file.path).expect("detail");
        assert_eq!(old_path, file.old_path);
        let mut added = 0u32;
        let mut removed = 0u32;
        for h in &detail.hunks {
            for l in &h.lines {
                assert!(
                    !l.content.contains("uncommitted-line"),
                    "uncommitted text leaked into branch diff"
                );
                match l.kind {
                    WorkspaceDiffLineKind::Add => added += 1,
                    WorkspaceDiffLineKind::Remove => removed += 1,
                    WorkspaceDiffLineKind::Context => {}
                }
            }
        }
        assert_eq!(
            file.added_lines,
            Some(added),
            "added mismatch for {}",
            file.path
        );
        assert_eq!(
            file.removed_lines,
            Some(removed),
            "removed mismatch for {}",
            file.path
        );
    }

    // Working-tree review returns only the uncommitted edits.
    let wt = review_changes_summary(&git, root, None, &protected).expect("wt summary");
    let wt_paths: Vec<&str> = wt.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(wt_paths, vec!["edit.txt", "uncommitted.txt"]);

    // Repo state is completely unchanged.
    assert_eq!(run_git(root, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(run_git(root, &["ls-files", "--stage"]), stage_before);
    assert_eq!(run_git(root, &["status", "--porcelain"]), status_before);
    assert_eq!(
        run_git(root, &["for-each-ref", "refs/heads/"]),
        branches_before
    );
    assert_eq!(
        std::fs::read(root.join(".git").join("index")).expect("read index after"),
        index_before
    );

    // Move feature one commit further; detail with the old RevisionPair returns the old content.
    std::fs::write(root.join("edit.txt"), "completely-new-commit\n").expect("write");
    run_git(root, &["add", "edit.txt"]);
    run_git(root, &["commit", "-m", "second feature commit"]);
    // A file named like the commit must not make the revision ambiguous for git.
    std::fs::write(root.join(&revs.merge_base), "x\n").expect("write");
    let (old_detail, _) =
        compare_detail(&git, root, &revs, &protected, "edit.txt").expect("old detail");
    let all_lines: String = old_detail
        .hunks
        .iter()
        .flat_map(|h| h.lines.iter().map(|l| l.content.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_lines.contains("line2-edited"));
    assert!(!all_lines.contains("completely-new-commit"));
}

#[test]
fn branch_comparison_edge_cases() {
    // 1. Unborn HEAD.
    let unborn_dir = TempDir::new().expect("unborn");
    run_git(unborn_dir.path(), &["init", "-b", "main"]);
    let git = find_git(None, unborn_dir.path()).expect("git");
    let unborn_choices = branch_choices(&git, unborn_dir.path()).expect("unborn choices");
    assert!(unborn_choices.default_base.is_none());
    assert_eq!(unborn_choices.current.as_deref(), Some("refs/heads/main"));

    // 2. Repo with no default base (neither origin/HEAD, main, nor master) + detached HEAD +
    //    unrelated histories + refused refs/OIDs + subfolder workspace.
    let dir = TempDir::new().expect("repo");
    let root = dir.path();
    run_git(root, &["init", "-b", "trunk"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::create_dir_all(root.join("sub")).expect("mkdir sub");
    std::fs::write(root.join("top.txt"), "top\n").expect("write");
    std::fs::write(root.join("sub").join("inside.txt"), "one\n").expect("write");
    run_git(root, &["add", "-A"]);
    run_git(root, &["commit", "-m", "root"]);
    run_git(root, &["tag", "v1"]);

    let choices = branch_choices(&git, root).expect("choices");
    assert!(choices.default_base.is_none());

    // Branch with a subfolder edit and a rename from outside the subfolder into sub/.
    run_git(root, &["checkout", "-b", "topic"]);
    std::fs::write(root.join("sub").join("inside.txt"), "one\ntwo\n").expect("write");
    std::fs::remove_file(root.join("top.txt")).expect("rm");
    std::fs::write(root.join("sub").join("moved_in.txt"), "top\n").expect("write");
    run_git(root, &["add", "-A"]);
    run_git(root, &["commit", "-m", "topic"]);

    let sub_root = root.join("sub");
    let sub_revs =
        resolve_comparison(&git, &sub_root, None, "refs/heads/trunk").expect("sub resolve");
    let sub_summary = compare_summary(&git, &sub_root, &sub_revs, &[]).expect("sub summary");
    let sub_paths: Vec<&str> = sub_summary.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(sub_paths, vec!["inside.txt", "moved_in.txt"]);
    let moved_in = sub_summary
        .files
        .iter()
        .find(|f| f.path == "moved_in.txt")
        .expect("moved_in");
    assert_eq!(moved_in.kind, ReviewFileKind::Added);
    assert_eq!(moved_in.old_path, None);
    assert_eq!(moved_in.added_lines, Some(1));
    assert_eq!(moved_in.removed_lines, Some(0));

    // Detached HEAD still resolves when branch is None.
    run_git(root, &["checkout", "--detach", "HEAD"]);
    let detached_choices = branch_choices(&git, root).expect("detached choices");
    assert!(detached_choices.current.is_none());
    let detached_revs =
        resolve_comparison(&git, root, None, "refs/heads/trunk").expect("detached resolve");
    assert_eq!(detached_revs, sub_revs);

    // Unborn orphan branch with a valid base returns "no commits yet".
    run_git(root, &["checkout", "--orphan", "empty-orphan"]);
    run_git(root, &["rm", "-rf", "."]);
    let unborn_err =
        resolve_comparison(&git, root, None, "refs/heads/trunk").expect_err("unborn err");
    assert!(
        unborn_err.to_string().contains("no commits yet"),
        "unexpected unborn error: {unborn_err}"
    );

    // Commit on orphan branch -> unrelated histories.
    std::fs::write(root.join("orphan.txt"), "hi\n").expect("write");
    run_git(root, &["add", "orphan.txt"]);
    run_git(root, &["commit", "-m", "orphan"]);
    let unrelated_err =
        resolve_comparison(&git, root, None, "refs/heads/trunk").expect_err("unrelated");
    assert!(
        unrelated_err.to_string().contains("share no history"),
        "unexpected unrelated error: {unrelated_err}"
    );

    // Refused refs.
    for bad in [
        "refs/heads/trunk~1",
        "refs/heads/x..y",
        "--help",
        "HEAD",
        "refs/tags/v1",
    ] {
        assert!(
            resolve_comparison(&git, root, Some("refs/heads/topic"), bad).is_err(),
            "expected base ref '{bad}' to be rejected"
        );
        assert!(
            resolve_comparison(&git, root, Some(bad), "refs/heads/trunk").is_err(),
            "expected branch ref '{bad}' to be rejected"
        );
    }

    // Refused non-hex OID.
    let bad_revs = ComparedRevisions {
        merge_base: "not-a-hex-oid".to_string(),
        tip: sub_revs.tip.clone(),
    };
    assert!(compare_summary(&git, root, &bad_revs, &[]).is_err());
    assert!(compare_detail(&git, root, &bad_revs, &[], "sub/inside.txt").is_err());

    // Blobless partial clone: diff falls back to --no-renames, returns partial with unreadable
    // rows, does not error, and does not fetch missing blobs.
    let src = TempDir::new().expect("src");
    run_git(src.path(), &["init", "-b", "main"]);
    run_git(src.path(), &["config", "uploadpack.allowFilter", "true"]);
    std::fs::write(src.path().join("a.txt"), "hello\n").expect("write");
    run_git(src.path(), &["add", "-A"]);
    run_git(src.path(), &["commit", "-m", "init"]);
    run_git(src.path(), &["checkout", "-b", "feat"]);
    std::fs::remove_file(src.path().join("a.txt")).expect("rm a");
    std::fs::write(src.path().join("b.txt"), "hello world\n").expect("write b");
    run_git(src.path(), &["add", "-A"]);
    run_git(src.path(), &["commit", "-m", "feat"]);

    let clone_parent = TempDir::new().expect("clone_parent");
    let clone_dir = clone_parent.path().join("clone");
    let src_url = format!(
        "file:///{}",
        src.path()
            .to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches('/')
    );
    run_git(
        clone_parent.path(),
        &[
            "clone",
            "--filter=blob:none",
            "--no-checkout",
            &src_url,
            &clone_dir.to_string_lossy(),
        ],
    );
    let clone_git = find_git(None, &clone_dir).expect("clone git");
    let missing_before = run_git(
        &clone_dir,
        &["rev-list", "--objects", "--missing=print", "--all"],
    );
    assert!(
        missing_before.contains('?'),
        "expected missing blobs in blobless clone"
    );

    let clone_revs = resolve_comparison(
        &clone_git,
        &clone_dir,
        Some("refs/remotes/origin/feat"),
        "refs/remotes/origin/main",
    )
    .expect("clone resolve");
    let clone_summary = compare_summary(&clone_git, &clone_dir, &clone_revs, &[])
        .expect("blobless summary should not error");
    assert!(clone_summary.partial, "expected partial on blobless clone");
    assert!(!clone_summary.files.is_empty());
    assert!(
        clone_summary
            .files
            .iter()
            .all(|f| f.unavailable == Some(ReviewUnavailableReason::MissingOrUnreadable)),
        "expected unreadable rows for missing blobs: {:?}",
        clone_summary.files
    );
    let missing_after = run_git(
        &clone_dir,
        &["rev-list", "--objects", "--missing=print", "--all"],
    );
    assert_eq!(missing_before, missing_after, "no blobs should be fetched");
}
