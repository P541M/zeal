use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeal_tools::{
    EditFileArgs, ListFilesArgs, ReadFileArgs, RunShellArgs, SearchFilesArgs, ToolError,
    WriteFileArgs, edit_file, list_files, read_file, run_shell, search_files, write_file,
};

#[test]
fn read_and_edit_file_preserves_crlf_and_rejects_stale_sha256() {
    let dir = TempDir::new().expect("tempdir");
    let file_path = dir.path().join("crlf.txt");
    std::fs::write(&file_path, b"line1\r\nline2\r\nline3\r\n").expect("write seed");

    let read = read_file(
        dir.path(),
        &ReadFileArgs {
            path: "crlf.txt".to_string(),
            start_line: Some(1),
            end_line: Some(3),
        },
    )
    .expect("read_file");
    assert_eq!(read.total_lines, 3);
    assert!(!read.truncated);
    assert!(read.content.contains("line2"));

    let edited = edit_file(
        dir.path(),
        &EditFileArgs {
            path: "crlf.txt".to_string(),
            old_text: Some("line2".to_string()),
            new_text: Some("LINE2".to_string()),
            patch: None,
            replace_all: false,
            expected_sha256: Some(read.sha256.clone()),
        },
    )
    .expect("edit_file");
    assert_eq!(edited.replacements, 1);
    assert_ne!(edited.sha256, read.sha256);
    assert!(edited.unified_diff.contains("-line2"));
    assert!(edited.unified_diff.contains("+LINE2"));

    let raw = std::fs::read_to_string(&file_path).expect("read raw");
    assert_eq!(raw, "line1\r\nLINE2\r\nline3\r\n", "CRLF must be preserved");

    let stale = edit_file(
        dir.path(),
        &EditFileArgs {
            path: "crlf.txt".to_string(),
            old_text: Some("line3".to_string()),
            new_text: Some("LINE3".to_string()),
            patch: None,
            replace_all: false,
            expected_sha256: Some(read.sha256),
        },
    );
    assert!(
        matches!(stale, Err(ToolError::StaleFile { .. })),
        "expected StaleFile, got: {stale:?}"
    );

    // Also verify write_file rejects stale hash and preserves CRLF on existing CRLF file.
    let wrote = write_file(
        dir.path(),
        &WriteFileArgs {
            path: "crlf.txt".to_string(),
            content: "a\nb\n".to_string(),
            expected_sha256: Some(edited.sha256),
        },
    )
    .expect("write_file");
    assert!(!wrote.sha256.is_empty());
    assert_eq!(
        std::fs::read_to_string(&file_path).expect("read after write"),
        "a\r\nb\r\n"
    );
}

#[test]
fn edit_file_supports_unified_diff_patch_and_rejects_ambiguous_replace() {
    let dir = TempDir::new().expect("tempdir");
    let file_path = dir.path().join("sample.rs");
    std::fs::write(
        &file_path,
        "fn main() {\n    let x = 1;\n    let y = 2;\n    println!(\"{x} {y}\");\n}\n",
    )
    .expect("seed");

    let patch = concat!(
        "--- a/sample.rs\n",
        "+++ b/sample.rs\n",
        "@@ -1,5 +1,5 @@\n",
        " fn main() {\n",
        "-    let x = 1;\n",
        "+    let x = 42;\n",
        "     let y = 2;\n",
        "     println!(\"{x} {y}\");\n",
        " }\n"
    );
    let patched = edit_file(
        dir.path(),
        &EditFileArgs {
            path: "sample.rs".to_string(),
            old_text: None,
            new_text: None,
            patch: Some(patch.to_string()),
            replace_all: false,
            expected_sha256: None,
        },
    )
    .expect("apply patch");
    assert_eq!(patched.replacements, 1);
    assert!(
        std::fs::read_to_string(&file_path)
            .expect("read patched")
            .contains("let x = 42;")
    );

    // Ambiguous old_text must be rejected when replace_all is false.
    let dup = dir.path().join("dup.txt");
    std::fs::write(&dup, "foo\nbar\nfoo\n").expect("seed dup");
    let res = edit_file(
        dir.path(),
        &EditFileArgs {
            path: "dup.txt".to_string(),
            old_text: Some("foo".to_string()),
            new_text: Some("baz".to_string()),
            patch: None,
            replace_all: false,
            expected_sha256: None,
        },
    );
    assert!(
        matches!(res, Err(ToolError::EditMismatch(_))),
        "expected EditMismatch for ambiguous replace, got: {res:?}"
    );
}

#[test]
fn search_and_list_respect_gitignore_zealignore_and_exclude_secrets() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    std::fs::write(root.join(".gitignore"), "ignored.txt\n").expect(".gitignore");
    std::fs::write(root.join(".zealignore"), "zeal_ignored.txt\n").expect(".zealignore");
    std::fs::write(root.join("ignored.txt"), "NEEDLE ignored\n").expect("ignored");
    std::fs::write(root.join("zeal_ignored.txt"), "NEEDLE zeal_ignored\n").expect("zeal_ignored");
    std::fs::write(root.join(".env"), "SECRET=NEEDLE\n").expect(".env");
    std::fs::write(root.join(".env.local"), "SECRET=NEEDLE\n").expect(".env.local");
    std::fs::write(root.join(".envrc"), "SECRET=NEEDLE\n").expect(".envrc");
    std::fs::write(root.join(".ENV-local"), "SECRET=NEEDLE\n").expect(".ENV-local");

    std::fs::create_dir_all(root.join(".git")).expect(".git dir");
    std::fs::write(root.join(".git/config"), "NEEDLE git\n").expect(".git/config");

    std::fs::create_dir_all(root.join(".zeal")).expect(".zeal dir");
    std::fs::write(root.join(".zeal/config.toml"), "NEEDLE zeal\n").expect(".zeal/config.toml");

    std::fs::create_dir_all(root.join("src")).expect("src dir");
    std::fs::write(root.join("src/lib.rs"), "pub const X: &str = \"NEEDLE\";\n")
        .expect("src/lib.rs");

    let matches = search_files(
        root,
        &SearchFilesArgs {
            query: "NEEDLE".to_string(),
            path: None,
            regex: false,
            case_insensitive: false,
            max_results: Some(50),
        },
    )
    .expect("search_files");
    assert_eq!(matches.len(), 1, "unexpected matches: {matches:?}");
    assert_eq!(matches[0].path, "src/lib.rs");
    assert_eq!(matches[0].line_number, 1);

    let files = list_files(
        root,
        &ListFilesArgs {
            path: None,
            max_results: Some(50),
        },
    )
    .expect("list_files");
    assert!(
        files.iter().any(|f| f == "src/lib.rs"),
        "missing src/lib.rs in {files:?}"
    );
    for forbidden in [
        ".env",
        ".env.local",
        ".envrc",
        ".ENV-local",
        ".git/config",
        ".zeal/config.toml",
        "ignored.txt",
        "zeal_ignored.txt",
    ] {
        assert!(
            !files.iter().any(|f| f == forbidden),
            "forbidden file leaked in list_files: {forbidden} in {files:?}"
        );
    }

    // Explicitly passing protected directories/files as `args.path` must still exclude them.
    for blocked_path in [
        ".git",
        ".git/config",
        ".zeal",
        ".zeal/config.toml",
        ".env",
        ".envrc",
        ".ENV-local",
    ] {
        let s = search_files(
            root,
            &SearchFilesArgs {
                query: "NEEDLE".to_string(),
                path: Some(blocked_path.to_string()),
                regex: false,
                case_insensitive: false,
                max_results: Some(50),
            },
        )
        .expect("search blocked path");
        assert!(
            s.is_empty(),
            "search_files leaked protected path '{blocked_path}': {s:?}"
        );
        let l = list_files(
            root,
            &ListFilesArgs {
                path: Some(blocked_path.to_string()),
                max_results: Some(50),
            },
        )
        .expect("list blocked path");
        assert!(
            l.is_empty(),
            "list_files leaked protected path '{blocked_path}': {l:?}"
        );
    }
}

#[tokio::test]
async fn run_shell_streams_output_scrubs_zeal_env_and_enforces_timeout_or_cancel() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    // Verify scrubbing of ZEAL_* env vars and output/pid hooks.
    // Safety: scoped test env var name unique to this test.
    unsafe {
        std::env::set_var("ZEAL_TEST_SECRET_MARKER", "SHOULD_BE_SCRUBBED_987");
    }
    let chunks = Arc::new(Mutex::new(Vec::<String>::new()));
    let chunks_cb = Arc::clone(&chunks);
    let spawned_pid = Arc::new(Mutex::new(None::<u32>));
    let spawned_cb = Arc::clone(&spawned_pid);

    #[cfg(windows)]
    let check_cmd =
        "echo MARKER_OK && if defined ZEAL_TEST_SECRET_MARKER (echo LEAKED) else (echo CLEAN)"
            .to_string();
    #[cfg(not(windows))]
    let check_cmd =
        "echo MARKER_OK; [ -z \"$ZEAL_TEST_SECRET_MARKER\" ] && echo CLEAN || echo LEAKED"
            .to_string();

    let out = run_shell(
        root,
        &RunShellArgs {
            command: check_cmd,
            cwd: None,
            timeout_secs: Some(10),
        },
        Some(Arc::new(move |chunk| {
            chunks_cb.lock().expect("chunks").push(chunk);
        })),
        Some(Arc::new(move |pid| {
            *spawned_cb.lock().expect("pid") = Some(pid);
        })),
        CancellationToken::new(),
    )
    .await
    .expect("run_shell check");

    unsafe {
        std::env::remove_var("ZEAL_TEST_SECRET_MARKER");
    }

    assert!(
        !out.timed_out,
        "timed out; exit={:?}, chunks={:?}, output={:?}",
        out.exit_code,
        *chunks.lock().expect("chunks"),
        out.output
    );
    assert!(out.output.contains("MARKER_OK"), "output: {}", out.output);
    assert!(out.output.contains("CLEAN"), "output: {}", out.output);
    assert!(!out.output.contains("LEAKED"), "output: {}", out.output);
    assert!(
        spawned_pid.lock().expect("pid").is_some_and(|p| p > 0),
        "expected non-zero spawned PID"
    );
    assert!(
        !chunks.lock().expect("chunks").is_empty(),
        "expected streamed chunks"
    );

    // Timeout enforcement.
    #[cfg(windows)]
    let sleep_cmd = "powershell -NoProfile -Command \"Start-Sleep -Seconds 15\"".to_string();
    #[cfg(not(windows))]
    let sleep_cmd = "sleep 15".to_string();

    let start = Instant::now();
    let timed = run_shell(
        root,
        &RunShellArgs {
            command: sleep_cmd.clone(),
            cwd: None,
            timeout_secs: Some(1),
        },
        None,
        None,
        CancellationToken::new(),
    )
    .await
    .expect("run_shell timeout returns Ok with timed_out=true");
    assert!(
        timed.timed_out,
        "expected timed_out=true; exit={:?}, output={:?}",
        timed.exit_code, timed.output
    );
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "timeout took too long: {:?}",
        start.elapsed()
    );

    // Cancel enforcement.
    let cancel = CancellationToken::new();
    let cancel_soon = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel_soon.cancel();
    });
    let cancel_start = Instant::now();
    let cancelled = run_shell(
        root,
        &RunShellArgs {
            command: sleep_cmd,
            cwd: None,
            timeout_secs: Some(30),
        },
        None,
        None,
        cancel,
    )
    .await;
    assert!(
        matches!(cancelled, Err(ToolError::Cancelled)),
        "expected Cancelled, got: {cancelled:?}"
    );
    assert!(
        cancel_start.elapsed() < Duration::from_secs(6),
        "cancel took too long: {:?}",
        cancel_start.elapsed()
    );
}

#[tokio::test]
async fn run_shell_respects_sandbox_policy_temp_dir_and_quotas() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    let sbx_tmp = dir.path().join("sbx-tmp");
    std::fs::create_dir_all(&ws).expect("create ws");

    let mut policy = zeal_sandbox::SandboxPolicy::for_workspace(
        zeal_protocol::SandboxMode::WorkspaceWrite,
        ws.clone(),
        sbx_tmp.clone(),
    );
    policy.max_memory_bytes = Some(512 * 1024 * 1024);
    policy.max_processes = Some(16);

    unsafe {
        std::env::set_var("ZEAL_TOOL_SBX_LEAK", "secret-456");
    }

    #[cfg(windows)]
    let cmd = "if defined ZEAL_TOOL_SBX_LEAK (echo LEAKED) else (echo CLEAN) & echo TEMP=%TEMP%"
        .to_string();
    #[cfg(not(windows))]
    let cmd =
        "[ -z \"$ZEAL_TOOL_SBX_LEAK\" ] && echo CLEAN || echo LEAKED; echo TEMP=$TEMP".to_string();

    let out = zeal_tools::run_shell_sandboxed(
        &ws,
        &RunShellArgs {
            command: cmd,
            cwd: None,
            timeout_secs: Some(10),
        },
        Some(&policy),
        None,
        None,
        CancellationToken::new(),
    )
    .await
    .expect("run_shell_sandboxed");

    unsafe {
        std::env::remove_var("ZEAL_TOOL_SBX_LEAK");
    }

    assert!(!out.timed_out);
    assert!(out.output.contains("CLEAN"), "output: {}", out.output);
    assert!(!out.output.contains("LEAKED"), "output: {}", out.output);
    let clean_tmp = sbx_tmp.to_string_lossy();
    let expected_tmp = clean_tmp.strip_prefix(r"\\?\").unwrap_or(&clean_tmp);
    assert!(
        out.output.contains(expected_tmp),
        "expected TEMP={expected_tmp} in output: {}",
        out.output
    );

    // Invalid workspace root must fail closed.
    let bad_policy = zeal_sandbox::SandboxPolicy::for_workspace(
        zeal_protocol::SandboxMode::WorkspaceWrite,
        dir.path().join("missing-ws"),
        sbx_tmp,
    );
    let err = zeal_tools::run_shell_sandboxed(
        &ws,
        &RunShellArgs {
            command: "echo hi".to_string(),
            cwd: None,
            timeout_secs: Some(5),
        },
        Some(&bad_policy),
        None,
        None,
        CancellationToken::new(),
    )
    .await;
    assert!(
        err.is_err(),
        "expected fail-closed error for invalid policy"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn windows_shell_runs_command_lines() {
    let dir = TempDir::new().unwrap();
    for file in ["npm.cmd", "first.bat", "first.cmd"] {
        std::fs::write(dir.path().join(file), "@echo version\r\n").unwrap();
    }
    for (command, code, expected) in [
        (".\\npm.cmd --version\necho SECOND", 0, "SECOND"),
        (".\\first.cmd\nexit 7", 7, "version"),
        (".\\first.bat\r\ncmd /d /c exit 9", 9, "version"),
        ("echo café 你好", 0, "café 你好"),
        ("echo 100%done%", 0, "100%done%"),
        ("for %i in (a b) do @echo item-%i", 0, "item-b"),
    ] {
        let out = run_shell(
            dir.path(),
            &RunShellArgs {
                command: command.into(),
                cwd: None,
                timeout_secs: Some(10),
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, Some(code), "{out:?}");
        assert!(out.output.contains(expected), "{out:?}");
    }
}

#[test]
fn mixed_endings_and_insertions_keep_exact_positions() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("mixed");
    std::fs::write(&file, "a\r\nb\nc\n").unwrap();
    let mut args = EditFileArgs {
        path: "mixed".into(),
        old_text: Some("c".into()),
        new_text: Some("C".into()),
        patch: None,
        replace_all: false,
        expected_sha256: None,
    };
    edit_file(dir.path(), &args).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\r\nb\nC\n");
    args.patch = Some("@@ -1,3 +1,3 @@\n a\n-b\n+B\n C\n".into());
    edit_file(dir.path(), &args).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\r\nB\nC\n");
}

#[test]
fn insertion_only_hunks_use_the_preceding_line() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("lines");
    std::fs::write(&file, "a\nb\nc\n").unwrap();
    edit_file(
        dir.path(),
        &EditFileArgs {
            path: "lines".into(),
            old_text: None,
            new_text: None,
            patch: Some(
                "@@ -0,0 +1 @@\n+start\n@@ -2,0 +4 @@\n+middle\n@@ -3,0 +6 @@\n+end\n".into(),
            ),
            replace_all: false,
            expected_sha256: None,
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "start\na\nb\nmiddle\nc\nend\n"
    );
}

#[test]
fn read_rejects_large_sparse_file_before_slicing() {
    let dir = TempDir::new().unwrap();
    std::fs::File::create(dir.path().join("large"))
        .unwrap()
        .set_len(32 * 1024 * 1024)
        .unwrap();
    let err = read_file(
        dir.path(),
        &ReadFileArgs {
            path: "large".into(),
            start_line: None,
            end_line: Some(1),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("16 MiB"));
}

#[test]
fn atomic_write_preserves_original_inode_and_permissions() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("file");
    let link = dir.path().join("original");
    std::fs::write(&path, "old").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
    }
    let permissions = path.metadata().unwrap().permissions();
    std::fs::hard_link(&path, &link).unwrap();
    let args = WriteFileArgs {
        path: "file".into(),
        content: "new".into(),
        expected_sha256: None,
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        assert!(write_file(dir.path(), &args).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
    write_file(dir.path(), &args).unwrap();
    assert_eq!(std::fs::read(link).unwrap(), b"old");
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    assert_eq!(path.metadata().unwrap().permissions(), permissions);
}

#[cfg(windows)]
#[tokio::test]
async fn run_shell_cancel_kills_grandchild_process_tree() {
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    let dir = TempDir::new().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();

    let cancel = CancellationToken::new();
    let cancel_child = cancel.clone();
    let root = dir.path().to_path_buf();
    let command = format!(
        "powershell -NoProfile -NonInteractive -Command \"$c=[Net.Sockets.TcpClient]::new('127.0.0.1',{port}); [void]$c.GetStream().ReadByte()\""
    );

    let shell_task = tokio::spawn(async move {
        run_shell(
            &root,
            &RunShellArgs {
                command,
                cwd: None,
                timeout_secs: Some(60),
            },
            None,
            None,
            cancel_child,
        )
        .await
    });

    let (mut grandchild_conn, _) = tokio::time::timeout(Duration::from_secs(20), listener.accept())
        .await
        .expect("grandchild should connect in time")
        .expect("accept grandchild");

    cancel.cancel();

    let shell_res = tokio::time::timeout(Duration::from_secs(10), shell_task)
        .await
        .expect("run_shell should stop promptly after cancel")
        .expect("join run_shell");
    assert!(
        matches!(shell_res, Err(ToolError::Cancelled)),
        "expected Cancelled, got {shell_res:?}"
    );

    let mut buf = [0u8; 1];
    let eof = tokio::time::timeout(Duration::from_secs(10), grandchild_conn.read(&mut buf))
        .await
        .expect("grandchild process outlived cancelled run_shell");
    assert!(matches!(eof, Ok(0) | Err(_)), "expected EOF/reset: {eof:?}");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_shell_handles_spaces_ampersand_unicode_and_verbatim_cwd() {
    let dir = TempDir::new().expect("tempdir");
    let tricky = dir.path().join("R & D プロジェクト café");
    std::fs::create_dir_all(&tricky).expect("mkdir tricky");
    std::fs::write(tricky.join("marker.txt"), "ok\n").expect("write marker");

    // Pass a canonicalized (\\?\) path to verify cmd_safe_path strips it for cmd.exe.
    let verbatim = std::fs::canonicalize(&tricky).expect("canonicalize");
    let out = run_shell(
        &verbatim,
        &RunShellArgs {
            command: "type marker.txt".to_string(),
            cwd: None,
            timeout_secs: Some(30),
        },
        None,
        None,
        CancellationToken::new(),
    )
    .await
    .expect("run_shell in tricky dir");
    assert_eq!(out.exit_code, Some(0), "{out:?}");
    assert!(out.output.contains("ok"), "{out:?}");
}
