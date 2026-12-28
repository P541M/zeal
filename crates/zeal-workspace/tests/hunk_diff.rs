use std::collections::HashSet;
use std::path::Path;
use tempfile::TempDir;
use zeal_workspace::{
    WorkspaceDiffHunk, WorkspaceDiffLine, WorkspaceDiffLineKind, WorkspaceError, WorkspaceFileDiff,
    WorkspaceFileDiffStatus, WorktreeManager, apply_selected_hunks, compute_worktree_diff,
    find_git,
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
    mgr.remove("wt-twice", true).expect("remove worktree");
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
