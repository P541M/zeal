use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zeal_core::mentions::{LocalContext, attach_local};
use zeal_core::{CommandOutcome, CoreEngine, EventStore, InProcessClient, ZealConfig};
use zeal_plugins::mention::find_mentions;
use zeal_protocol::{ClientCommand, EventEnvelope, SecretText, ServerEvent};

fn new_engine(dir: &TempDir) -> Arc<CoreEngine> {
    let db = dir.path().join("state").join("zeal.db");
    std::fs::create_dir_all(db.parent().expect("parent")).expect("mkdir state");
    let store = EventStore::open(&db).expect("open store");
    Arc::new(CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        dir.path().join("state"),
        zeal_core::BackendRegistry::echo_only(),
        zeal_protocol::BackendKind::Echo,
    ))
}

async fn create_session(engine: &CoreEngine, workspace: &std::path::Path) -> String {
    match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: workspace.to_string_lossy().into_owned(),
                title: Some("Phase 4B".to_string()),
                backend: None,
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create session")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted with session_id, got {other:?}"),
    }
}

async fn recv_event(client: &mut InProcessClient) -> EventEnvelope {
    timeout(Duration::from_secs(10), client.recv_event())
        .await
        .expect("timed out waiting for event")
        .expect("recv_event failed")
        .expect("unexpected EOF")
}

#[tokio::test]
async fn workspace_file_browser_lists_non_secret_files_and_blocks_env_and_traversal() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join("src").join("sub")).expect("mkdir src/sub");
    std::fs::create_dir_all(ws.join(".git")).expect("mkdir .git");
    std::fs::create_dir_all(ws.join(".zeal")).expect("mkdir .zeal");
    std::fs::write(ws.join("README.md"), "# Hello\nWorld\n").expect("write readme");
    std::fs::write(
        ws.join("src").join("main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .expect("write main.rs");
    std::fs::write(
        ws.join("src").join("sub").join("deep.rs"),
        "pub fn x() {}\n",
    )
    .expect("write deep.rs");
    std::fs::write(ws.join(".env.local"), "API_KEY=secret123\n").expect("write .env.local");
    std::fs::write(ws.join("secret.pem"), "-----BEGIN PRIVATE KEY-----\n").expect("write pem");
    std::fs::write(ws.join(".git").join("config"), "[core]\n").expect("write git config");
    std::fs::write(ws.join(".zeal").join("config.toml"), "").expect("write zeal config");
    std::fs::write(ws.join(".gitignore"), "ignored.log\n").expect("write .gitignore");
    std::fs::write(ws.join(".zealignore"), "zealignored.tmp\n").expect("write .zealignore");
    std::fs::write(ws.join("ignored.log"), "noise\n").expect("write ignored.log");
    std::fs::write(ws.join("zealignored.tmp"), "noise\n").expect("write zealignored.tmp");
    std::fs::write(ws.join("binary.bin"), b"\x00\x01\x02\xff\xfe").expect("write binary");
    std::fs::write(dir.path().join("outside.txt"), "OUTSIDE_SECRET\n").expect("write outside");

    // Large file with 1000 lines to verify 800-line / 64 KiB cap.
    let big: String = (1..=1000).map(|i| format!("line-{i:04}\n")).collect();
    std::fs::write(ws.join("big.txt"), &big).expect("write big.txt");

    let engine = new_engine(&dir);
    let session_id = create_session(&engine, &ws).await;

    // 1. Root listing is non-recursive, directories first, respects ignores & exclusions.
    let list_outcome = engine
        .handle_command(
            ClientCommand::ListWorkspaceFiles {
                session_id: session_id.clone(),
                path: None,
                request_id: None,
            },
            true,
        )
        .await
        .expect("list root");
    let entries = match list_outcome {
        CommandOutcome::Direct(ServerEvent::WorkspaceFileList { entries, .. }) => entries,
        other => panic!("expected WorkspaceFileList, got {other:?}"),
    };
    let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"src"), "expected src dir: {paths:?}");
    assert!(
        paths.contains(&"README.md"),
        "expected README.md: {paths:?}"
    );
    assert!(
        !paths.contains(&"src/main.rs"),
        "root listing must not be recursive: {paths:?}"
    );
    assert!(
        !paths.contains(&".env.local"),
        "must exclude .env.local: {paths:?}"
    );
    assert!(!paths.contains(&".git"), "must exclude .git: {paths:?}");
    assert!(!paths.contains(&".zeal"), "must exclude .zeal: {paths:?}");
    assert!(
        !paths.contains(&"secret.pem"),
        "must exclude secret.pem: {paths:?}"
    );
    assert!(
        !paths.contains(&"ignored.log"),
        "must respect .gitignore: {paths:?}"
    );
    assert!(
        !paths.contains(&"zealignored.tmp"),
        "must respect .zealignore: {paths:?}"
    );
    // Directories come before files.
    let first_file_idx = entries
        .iter()
        .position(|e| !e.is_dir)
        .expect("at least one file");
    assert!(
        entries[..first_file_idx].iter().all(|e| e.is_dir),
        "directories must come first: {entries:?}"
    );

    // 2. Subdirectory listing.
    let sub_outcome = engine
        .handle_command(
            ClientCommand::ListWorkspaceFiles {
                session_id: session_id.clone(),
                path: Some("src".to_string()),
                request_id: None,
            },
            true,
        )
        .await
        .expect("list src");
    let sub_entries = match sub_outcome {
        CommandOutcome::Direct(ServerEvent::WorkspaceFileList { entries, .. }) => entries,
        other => panic!("expected WorkspaceFileList for src, got {other:?}"),
    };
    assert_eq!(sub_entries[0].path, "src/sub");
    assert!(sub_entries[0].is_dir);
    assert!(
        sub_entries
            .iter()
            .any(|e| e.path == "src/main.rs" && !e.is_dir)
    );
    assert!(!sub_entries.iter().any(|e| e.path == "src/sub/deep.rs"));

    // 3. Read valid file and line range.
    let read_ok = engine
        .handle_command(
            ClientCommand::ReadWorkspaceFile {
                session_id: session_id.clone(),
                path: "src/main.rs".to_string(),
                start_line: Some(2),
                end_line: Some(2),
                request_id: None,
            },
            true,
        )
        .await
        .expect("read main.rs");
    match read_ok {
        CommandOutcome::Direct(ServerEvent::WorkspaceFileContent {
            path,
            start_line,
            total_lines,
            truncated,
            content,
            ..
        }) => {
            assert_eq!(path, "src/main.rs");
            assert_eq!(start_line, 2);
            assert_eq!(total_lines, 3);
            assert!(!truncated);
            assert_eq!(content, "    println!(\"hi\");");
        }
        other => panic!("expected WorkspaceFileContent, got {other:?}"),
    }

    // 4. Large file is capped at 800 lines with truncated=true.
    let read_big = engine
        .handle_command(
            ClientCommand::ReadWorkspaceFile {
                session_id: session_id.clone(),
                path: "big.txt".to_string(),
                start_line: None,
                end_line: None,
                request_id: None,
            },
            true,
        )
        .await
        .expect("read big.txt");
    match read_big {
        CommandOutcome::Direct(ServerEvent::WorkspaceFileContent {
            start_line,
            total_lines,
            truncated,
            content,
            ..
        }) => {
            assert_eq!(start_line, 1);
            assert_eq!(total_lines, 1000);
            assert!(truncated);
            assert_eq!(content.lines().count(), 800);
        }
        other => panic!("expected WorkspaceFileContent for big.txt, got {other:?}"),
    }

    // 5. Protected paths (existing vs nonexistent) return identical error text.
    let err_env_exists = match engine
        .handle_command(
            ClientCommand::ReadWorkspaceFile {
                session_id: session_id.clone(),
                path: ".env.local".to_string(),
                start_line: None,
                end_line: None,
                request_id: None,
            },
            true,
        )
        .await
        .expect("read .env.local")
    {
        CommandOutcome::Rejected { reason } => reason,
        other => panic!("expected Rejected for .env.local, got {other:?}"),
    };
    let err_env_missing = match engine
        .handle_command(
            ClientCommand::ReadWorkspaceFile {
                session_id: session_id.clone(),
                path: ".env.doesnotexist".to_string(),
                start_line: None,
                end_line: None,
                request_id: None,
            },
            true,
        )
        .await
        .expect("read .env.doesnotexist")
    {
        CommandOutcome::Rejected { reason } => reason,
        other => panic!("expected Rejected for .env.doesnotexist, got {other:?}"),
    };
    assert_eq!(
        err_env_exists, err_env_missing,
        "protected path errors must not reveal whether a file exists"
    );

    // 6. Traversal, binary, directory, ADS, and Windows device names are rejected.
    for bad_path in [
        "../outside.txt",
        "binary.bin",
        "src",
        "README.md:secretstream",
        "CON",
        "NUL",
        "src/NUL.txt",
    ] {
        let outcome = engine
            .handle_command(
                ClientCommand::ReadWorkspaceFile {
                    session_id: session_id.clone(),
                    path: bad_path.to_string(),
                    start_line: None,
                    end_line: None,
                    request_id: None,
                },
                true,
            )
            .await
            .expect("read bad path");
        assert!(
            matches!(outcome, CommandOutcome::Rejected { .. }),
            "expected Rejected for '{bad_path}', got {outcome:?}"
        );
    }

    // 7. Listing a protected directory is rejected.
    let list_git = engine
        .handle_command(
            ClientCommand::ListWorkspaceFiles {
                session_id: session_id.clone(),
                path: Some(".git".to_string()),
                request_id: None,
            },
            true,
        )
        .await
        .expect("list .git");
    assert!(matches!(list_git, CommandOutcome::Rejected { .. }));

    // 8. Symlink / Windows junction pointing outside workspace is omitted from listing and rejected on read.
    let outside_dir = dir.path().join("outside_dir");
    std::fs::create_dir_all(&outside_dir).expect("mkdir outside_dir");
    std::fs::write(outside_dir.join("leak.txt"), "ESCAPED_SECRET\n").expect("write leak.txt");
    let link_path = ws.join("escape_link");
    #[cfg(windows)]
    let link_created = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link_path.to_string_lossy(),
            &outside_dir.to_string_lossy(),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    #[cfg(unix)]
    let link_created = std::os::unix::fs::symlink(&outside_dir, &link_path).is_ok();

    if link_created {
        let list_after_link = engine
            .handle_command(
                ClientCommand::ListWorkspaceFiles {
                    session_id: session_id.clone(),
                    path: None,
                    request_id: None,
                },
                true,
            )
            .await
            .expect("list after link");
        if let CommandOutcome::Direct(ServerEvent::WorkspaceFileList { entries, .. }) =
            list_after_link
        {
            assert!(
                !entries.iter().any(|e| e.path == "escape_link"),
                "escaping link must not be listed: {entries:?}"
            );
        } else {
            panic!("expected WorkspaceFileList");
        }

        let read_through_link = engine
            .handle_command(
                ClientCommand::ReadWorkspaceFile {
                    session_id: session_id.clone(),
                    path: "escape_link/leak.txt".to_string(),
                    start_line: None,
                    end_line: None,
                    request_id: None,
                },
                true,
            )
            .await
            .expect("read through link");
        assert!(
            matches!(read_through_link, CommandOutcome::Rejected { .. }),
            "reading through escaping link must be rejected: {read_through_link:?}"
        );
    }
}

async fn read_file(
    engine: &CoreEngine,
    session_id: &str,
    path: &str,
    lines: (Option<usize>, Option<usize>),
) -> (String, usize, String) {
    let outcome = engine
        .handle_command(
            ClientCommand::ReadWorkspaceFile {
                session_id: session_id.to_string(),
                path: path.to_string(),
                start_line: lines.0,
                end_line: lines.1,
                request_id: None,
            },
            true,
        )
        .await
        .expect("read");
    match outcome {
        CommandOutcome::Direct(ServerEvent::WorkspaceFileContent {
            path,
            total_lines,
            content,
            ..
        }) => (path, total_lines, content),
        other => panic!("expected WorkspaceFileContent for {path}, got {other:?}"),
    }
}

#[tokio::test]
async fn file_viewer_keeps_line_numbers_and_the_requested_path() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join("src")).expect("mkdir");
    std::fs::write(ws.join("blank.txt"), "\n\nthird\n\nfifth\n").expect("write");
    // The long line ends in the middle of a read block, and more lines follow in it.
    let long = "x".repeat(70_000);
    std::fs::write(ws.join("long.txt"), format!("{long}\nsecond\nthird\n")).expect("write");
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").expect("write");
    let engine = new_engine(&dir);
    let session = create_session(&engine, &ws).await;

    let (_, total, content) = read_file(&engine, &session, "blank.txt", (None, None)).await;
    assert_eq!((total, content.as_str()), (5, "\n\nthird\n\nfifth"));
    let (_, _, content) = read_file(&engine, &session, "blank.txt", (Some(4), Some(5))).await;
    assert_eq!(content, "\nfifth");

    let (_, total, content) = read_file(&engine, &session, "long.txt", (Some(2), None)).await;
    assert_eq!((total, content.as_str()), (3, "second\nthird"));

    #[cfg(windows)]
    let linked = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([ws.join("linked"), ws.join("src")])
        .output()
        .is_ok_and(|out| out.status.success());
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(ws.join("src"), ws.join("linked")).is_ok();
    assert!(linked, "failed to create a link");
    let (path, _, content) = read_file(&engine, &session, "linked/main.rs", (None, None)).await;
    assert_eq!(
        (path.as_str(), content.as_str()),
        ("linked/main.rs", "fn main() {}")
    );
    engine.shutdown().await;
}

#[tokio::test]
async fn at_mention_line_range_resolves_gui_format() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    let content: String = (1..=40).map(|i| format!("line-{i:02}\n")).collect();
    std::fs::write(dir.path().join("src").join("state.rs"), &content).expect("write state.rs");

    let found = find_mentions("Check @src/state.rs:12-25 please", &[]);
    assert_eq!(found.len(), 1, "expected 1 mention, got {found:?}");

    let ctx = LocalContext::new(dir.path().to_path_buf(), Vec::new(), None);
    let cancel = CancellationToken::new();
    let att = attach_local(&ctx, &found[0], 64_000, &cancel)
        .await
        .expect("attachment");
    assert!(att.item.error.is_none(), "error: {:?}", att.item.error);
    let block = att.block.expect("block");
    assert!(block.contains("line-12"), "{block}");
    assert!(block.contains("line-25"), "{block}");
    assert!(!block.contains("line-11"), "{block}");
    assert!(!block.contains("line-26"), "{block}");
}

/// The ID printed as `CHILD=<pid>`, once it is complete.
fn child_pid(output: &str) -> Option<u32> {
    output.split("CHILD=").skip(1).find_map(|rest| {
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        rest[..digits].parse().ok()
    })
}

#[cfg(windows)]
fn is_alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
}

#[cfg(unix)]
fn is_alive(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| {
            let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
            !state.is_empty() && !state.starts_with('Z')
        })
}

#[tokio::test]
async fn interactive_terminal_runs_commands_and_ends_with_everything_it_started() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    let engine = new_engine(&dir);

    let mut client = InProcessClient::connect(Arc::clone(&engine))
        .await
        .expect("connect");

    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: ws.to_string_lossy().into_owned(),
            title: Some("Term".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");

    let created = recv_event(&mut client).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe");
    let replay = recv_event(&mut client).await;
    assert!(matches!(replay.event, ServerEvent::ReplayComplete { .. }));

    client
        .send_command(ClientCommand::StartTerminal {
            session_id: session_id.clone(),
            cols: 100,
            rows: 30,
        })
        .await
        .expect("start terminal");

    let started = recv_event(&mut client).await;
    let first_id = match started.event {
        ServerEvent::TerminalStarted {
            terminal_id, tail, ..
        } if tail.is_empty() => terminal_id,
        other => panic!("expected TerminalStarted, got {other:?}"),
    };

    // The shell also shows what is typed, so the marker is not part of the input. The
    // process in the background must end with the terminal.
    #[cfg(windows)]
    let cmd_input = concat!(
        "start /b powershell -NoProfile -NonInteractive -Command ",
        "\"'CHILD='+$PID; Start-Sleep 300\"\r\n",
        "echo PTY_%OS%_OK\r\n"
    );
    #[cfg(windows)]
    let marker = "PTY_Windows_NT_OK";
    #[cfg(not(windows))]
    let cmd_input = "sleep 300 & echo CHILD=$!\necho PTY_$((90+9))_OK\n";
    #[cfg(not(windows))]
    let marker = "PTY_99_OK";

    client
        .send_command(ClientCommand::RunTerminalInput {
            session_id: session_id.clone(),
            data: SecretText::from(cmd_input),
        })
        .await
        .expect("run input");

    let mut collected = String::new();
    let mut last_seq = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !collected.contains(marker) || child_pid(&collected).is_none() {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "timed out waiting for {marker}; got: {collected:?}"
        );
        let env = timeout(rem, client.recv_event())
            .await
            .expect("recv timeout")
            .expect("recv ok")
            .expect("not eof");
        if let ServerEvent::TerminalOutput {
            session_id: sid,
            terminal_id,
            output_seq,
            data,
        } = env.event
        {
            assert_eq!((sid.as_str(), terminal_id), (session_id.as_str(), first_id));
            assert_eq!(output_seq, last_seq + 1);
            last_seq = output_seq;
            collected.push_str(&data);
        }
    }

    // Second StartTerminal does NOT spawn a second shell and returns the recent tail.
    let mut client2 = InProcessClient::connect(Arc::clone(&engine))
        .await
        .expect("connect client2");
    client2
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe client2");
    loop {
        let ev = recv_event(&mut client2).await;
        if matches!(ev.event, ServerEvent::ReplayComplete { .. }) {
            break;
        }
    }
    client2
        .send_command(ClientCommand::StartTerminal {
            session_id: session_id.clone(),
            cols: 100,
            rows: 30,
        })
        .await
        .expect("second start terminal");
    let tail_ev = recv_event(&mut client2).await;
    match tail_ev.event {
        ServerEvent::TerminalStarted {
            session_id: sid,
            terminal_id,
            output_seq,
            tail,
        } => {
            assert_eq!((sid.as_str(), terminal_id), (session_id.as_str(), first_id));
            assert!(output_seq >= last_seq);
            assert!(
                tail.contains(marker),
                "expected tail to include recent output, got: {tail:?}"
            );
        }
        other => panic!("expected TerminalStarted on re-attach, got {other:?}"),
    }

    // Resize succeeds.
    client
        .send_command(ClientCommand::ResizeTerminal {
            session_id: session_id.clone(),
            cols: 80,
            rows: 24,
        })
        .await
        .expect("resize terminal");

    // Close emits TerminalExited.
    client
        .send_command(ClientCommand::CloseTerminal {
            session_id: session_id.clone(),
        })
        .await
        .expect("close terminal");

    let exit_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut saw_exited = false;
    while !saw_exited {
        let rem = exit_deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for TerminalExited");
        let env = timeout(rem, client.recv_event())
            .await
            .expect("recv timeout")
            .expect("recv ok")
            .expect("not eof");
        if matches!(
            env.event,
            ServerEvent::TerminalExited {
                session_id: ref sid,
                ..
            } if sid == &session_id
        ) {
            saw_exited = true;
        }
    }

    let child = child_pid(&collected).expect("child pid");
    let gone = async {
        while is_alive(child) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(Duration::from_secs(10), gone)
        .await
        .expect("a background process outlived the terminal");

    // A new terminal has a higher id, so clients can tell late events of the first one.
    let outcome = engine
        .handle_command(
            ClientCommand::StartTerminal {
                session_id: session_id.clone(),
                cols: 80,
                rows: 24,
            },
            true,
        )
        .await
        .expect("start again");
    assert!(
        matches!(
            &outcome,
            CommandOutcome::Direct(ServerEvent::TerminalStarted { terminal_id, tail, .. })
                if *terminal_id > first_id && tail.is_empty()
        ),
        "got {outcome:?}"
    );

    // Terminal events must NOT be persisted in SQLite.
    let persisted = engine.events_since(&session_id, 0).await.expect("events");
    assert!(
        persisted.iter().all(|e| !matches!(
            e.event,
            ServerEvent::TerminalStarted { .. }
                | ServerEvent::TerminalOutput { .. }
                | ServerEvent::TerminalExited { .. }
        )),
        "terminal events must not be saved in SQLite: {persisted:?}"
    );

    engine.shutdown().await;
}

#[tokio::test]
async fn unprivileged_caller_rejected_on_terminal_commands() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    let engine = new_engine(&dir);
    let session_id = create_session(&engine, &ws).await;

    for cmd in [
        ClientCommand::StartTerminal {
            session_id: session_id.clone(),
            cols: 80,
            rows: 24,
        },
        ClientCommand::RunTerminalInput {
            session_id: session_id.clone(),
            data: SecretText::from("echo hi\n"),
        },
        ClientCommand::ResizeTerminal {
            session_id: session_id.clone(),
            cols: 80,
            rows: 24,
        },
        ClientCommand::CloseTerminal {
            session_id: session_id.clone(),
        },
    ] {
        let outcome = engine
            .handle_command(cmd, false)
            .await
            .expect("handle command");
        assert!(
            matches!(outcome, CommandOutcome::Rejected { .. }),
            "expected Rejected for unprivileged caller, got {outcome:?}"
        );
    }

    // Invalid dimensions and oversized input are rejected even for privileged callers.
    for bad_cmd in [
        ClientCommand::StartTerminal {
            session_id: session_id.clone(),
            cols: 0,
            rows: 24,
        },
        ClientCommand::StartTerminal {
            session_id: session_id.clone(),
            cols: 1001,
            rows: 24,
        },
        ClientCommand::ResizeTerminal {
            session_id: session_id.clone(),
            cols: 80,
            rows: 0,
        },
        ClientCommand::RunTerminalInput {
            session_id: session_id.clone(),
            data: SecretText::from("x".repeat(100_000)),
        },
    ] {
        let outcome = engine
            .handle_command(bad_cmd, true)
            .await
            .expect("handle bad cmd");
        assert!(
            matches!(outcome, CommandOutcome::Rejected { .. }),
            "expected Rejected for invalid terminal args, got {outcome:?}"
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn workspace_files_handle_spaces_unicode_and_long_paths_on_windows() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("R & D プロジェクト");
    std::fs::create_dir_all(&ws).expect("mkdir ws");

    // Build a nested directory exceeding 260 characters.
    let seg = "long_segment_日本語_1234567890_abcdefghij";
    let rel_dir = format!("{seg}/{seg}/{seg}/{seg}/{seg}/{seg}");
    let abs_dir = std::path::PathBuf::from(format!(
        r"\\?\{}\{}",
        ws.display(),
        rel_dir.replace('/', "\\")
    ));
    assert!(
        abs_dir.as_os_str().to_string_lossy().len() > 260,
        "test path must exceed 260 chars: {}",
        abs_dir.display()
    );
    std::fs::create_dir_all(&abs_dir).expect("mkdir long dir");
    std::fs::write(abs_dir.join("notes café.txt"), "hello long unicode\n").expect("write file");

    let engine = new_engine(&dir);
    let session_id = create_session(&engine, &ws).await;

    let listed = engine
        .handle_command(
            ClientCommand::ListWorkspaceFiles {
                session_id: session_id.clone(),
                path: Some(rel_dir.clone()),
                request_id: None,
            },
            true,
        )
        .await
        .expect("list long dir");
    let entries = match listed {
        CommandOutcome::Direct(ServerEvent::WorkspaceFileList { entries, .. }) => entries,
        other => panic!("expected WorkspaceFileList, got {other:?}"),
    };
    let rel_file = format!("{rel_dir}/notes café.txt");
    assert!(
        entries.iter().any(|e| e.path == rel_file),
        "expected {rel_file} in {entries:?}"
    );

    let read = engine
        .handle_command(
            ClientCommand::ReadWorkspaceFile {
                session_id,
                path: rel_file,
                start_line: None,
                end_line: None,
                request_id: None,
            },
            true,
        )
        .await
        .expect("read long file");
    match read {
        CommandOutcome::Direct(ServerEvent::WorkspaceFileContent { content, .. }) => {
            assert!(content.contains("hello long unicode"), "{content}");
        }
        other => panic!("expected WorkspaceFileContent, got {other:?}"),
    }
}

#[tokio::test]
async fn terminal_shell_detection_resolution_and_running_job_preservation() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).expect("mkdir ws");

    let engine = Arc::new(
        Arc::into_inner(new_engine(&dir))
            .expect("sole owner")
            .with_extensions(
                dir.path().to_path_buf(),
                Arc::new(zeal_llm::InMemorySecretStore::new()),
            ),
    );
    let info = engine
        .handle_command(ClientCommand::GetTerminalInfo, true)
        .await
        .expect("get terminal info");
    let (shells, default_label) = match info {
        CommandOutcome::Direct(ServerEvent::TerminalInfo {
            detected_shells,
            default_shell_label,
        }) => (detected_shells, default_shell_label),
        other => panic!("expected TerminalInfo, got {other:?}"),
    };
    assert!(!default_label.is_empty());
    assert!(!shells.is_empty(), "expected at least one detected shell");
    for s in &shells {
        assert!(
            std::path::Path::new(&s.path).is_absolute(),
            "detected shell path must be absolute: {}",
            s.path
        );
    }

    // Platform default resolves cleanly; unavailable or untrusted shells are rejected.
    assert!(zeal_core::terminal::resolve_shell_program(None).is_ok());
    let unavailable = zeal_core::terminal::resolve_shell_program(Some("unavailable-shell-9999"));
    assert!(unavailable.is_err());
    let untrusted = zeal_core::terminal::resolve_shell_program(Some(r"C:\untrusted\evil.exe"));
    assert!(untrusted.is_err());

    #[cfg(windows)]
    {
        assert!(
            shells
                .iter()
                .any(|s| s.id == "powershell" || s.id == "pwsh"),
            "expected PowerShell in detected shells on Windows: {shells:?}"
        );
        assert!(zeal_core::terminal::resolve_shell_program(Some("powershell")).is_ok());
    }

    // Start a live terminal on session A, then change [terminal] shell to an unavailable value.
    // Session A's running shell must remain intact; a new terminal on session B must be rejected.
    let sid_a = create_session(&engine, &ws).await;
    let sid_b = create_session(&engine, &ws).await;

    let started_a = engine
        .handle_command(
            ClientCommand::StartTerminal {
                session_id: sid_a.clone(),
                cols: 80,
                rows: 24,
            },
            true,
        )
        .await
        .expect("start terminal A");
    assert!(matches!(
        started_a,
        CommandOutcome::Direct(ServerEvent::TerminalStarted { .. })
    ));

    let updated = engine
        .handle_command(
            ClientCommand::UpdateSettings {
                raw_toml: "[terminal]\nshell = \"unavailable-shell-9999\"\n"
                    .to_string()
                    .into(),
                expected_sha256: None,
            },
            true,
        )
        .await
        .expect("update settings");
    assert!(
        matches!(updated, CommandOutcome::Accepted { .. }),
        "{updated:?}"
    );

    // Existing running terminal on session A still accepts input without interruption.
    let input_a = engine
        .handle_command(
            ClientCommand::RunTerminalInput {
                session_id: sid_a.clone(),
                data: "echo alive\r\n".to_string().into(),
            },
            true,
        )
        .await
        .expect("input to running terminal A");
    assert!(matches!(input_a, CommandOutcome::Accepted { .. }));

    // New terminal on session B fails closed because the configured shell is unavailable.
    let started_b = engine
        .handle_command(
            ClientCommand::StartTerminal {
                session_id: sid_b,
                cols: 80,
                rows: 24,
            },
            true,
        )
        .await
        .expect("start terminal B");
    match started_b {
        CommandOutcome::Rejected { reason } => {
            assert!(
                reason.contains("unavailable-shell-9999"),
                "unexpected rejection reason: {reason}"
            );
        }
        other => panic!("expected Rejected for unavailable shell, got {other:?}"),
    }

    let _ = engine
        .handle_command(ClientCommand::CloseTerminal { session_id: sid_a }, true)
        .await;
}
