use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::claude::{ClaudeCodeBackend, ClaudeCodeConfig, run_stdio_protocol};
use zeal_agents::process::{ManagedChild, scrubbed_child_env};
use zeal_agents::{
    AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply, BackendTurnRequest,
    PermissionCallback,
};

const STREAMING_FIXTURE: &str = include_str!("fixtures/claude_streaming_turn.ndjson");
const PERMISSION_FIXTURE: &str = include_str!("fixtures/claude_permission_turn.ndjson");

#[tokio::test]
async fn parses_recorded_streaming_turn_and_ignores_unknown_events() {
    let (mut child_stdin_read, app_stdin_write) = tokio::io::duplex(8192);
    let (mut child_stdout_write, app_stdout_read) = tokio::io::duplex(8192);

    let writer = tokio::spawn(async move {
        let mut lines = BufReader::new(&mut child_stdin_read).lines();
        let _first = lines
            .next_line()
            .await
            .expect("read prompt")
            .expect("prompt");
        child_stdout_write
            .write_all(STREAMING_FIXTURE.as_bytes())
            .await
            .expect("write fixture");
        child_stdout_write.shutdown().await.expect("shutdown");
    });

    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let on_perm = Arc::new(|_q: BackendPermissionQuery| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
            as std::pin::Pin<Box<dyn std::future::Future<Output = BackendPermissionReply> + Send>>
    });

    run_stdio_protocol(
        BufReader::new(app_stdout_read),
        app_stdin_write,
        "hi".to_string(),
        tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("run_stdio_protocol");

    writer.await.expect("writer join");

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }

    assert_eq!(
        events[0],
        BackendEvent::ExternalSessionId("claude-sess-123".to_string())
    );
    assert_eq!(
        events[1],
        BackendEvent::ModelReported("claude-sonnet-4-6".to_string())
    );
    assert_eq!(
        events[2],
        BackendEvent::ThinkingDelta("Inspecting repo".to_string())
    );
    assert_eq!(events[3], BackendEvent::TokenDelta("Hello ".to_string()));
    assert_eq!(
        events[4],
        BackendEvent::ModelReported("claude-sonnet-4-6".to_string())
    );
    assert!(matches!(
        &events[5],
        BackendEvent::ToolCallStarted {
            call_id,
            tool_name,
            input_summary,
            target,
            ..
        } if call_id == "toolu_1"
            && tool_name == "Bash"
            && input_summary.contains("cargo test")
            && target.as_deref().is_some_and(|t| t.contains("cargo test"))
    ));
    assert!(matches!(
        &events[6],
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error: false,
            status: zeal_protocol::ToolCallStatus::Completed,
            output: Some(_),
            ..
        } if call_id == "toolu_1"
    ));
    assert_eq!(events[7], BackendEvent::TokenDelta("world!".to_string()));
    assert_eq!(
        events[8],
        BackendEvent::UsageUpdated {
            input_tokens: Some(120),
            cached_tokens: Some(20),
            output_tokens: Some(15),
            cost_micros: Some(12_300),
            context_window_tokens: Some(300_000),
        }
    );
    assert_eq!(events[9], BackendEvent::TurnCompleted);
    assert_eq!(events.len(), 10);
}

#[tokio::test(start_paused = true)]
async fn routes_can_use_tool_control_request_and_writes_allow_or_deny_response() {
    for allow in [true, false] {
        let (child_stdin_read, app_stdin_write) = tokio::io::duplex(8192);
        let (mut child_stdout_write, app_stdout_read) = tokio::io::duplex(8192);

        let reply_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(child_stdin_read).lines();
            let _prompt = reader
                .next_line()
                .await
                .expect("prompt line")
                .expect("some");
            let fixture_lines: Vec<&str> = PERMISSION_FIXTURE.lines().collect();
            child_stdout_write
                .write_all(format!("{}\n{}\n", fixture_lines[0], fixture_lines[1]).as_bytes())
                .await
                .expect("write init + control_request");
            child_stdout_write.flush().await.expect("flush");

            let control_resp_line = reader
                .next_line()
                .await
                .expect("read control_response")
                .expect("some line");
            let parsed: serde_json::Value =
                serde_json::from_str(&control_resp_line).expect("parse control_response");

            child_stdout_write
                .write_all(format!("{}\n{}\n", fixture_lines[2], fixture_lines[3]).as_bytes())
                .await
                .expect("write rest");
            child_stdout_write.shutdown().await.expect("shutdown");
            parsed
        });

        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let on_perm = Arc::new(move |q: BackendPermissionQuery| {
            let input = q.input.clone();
            Box::pin(async move {
                assert_eq!(q.request_id, "req-bash-1");
                assert_eq!(q.tool_name, "Bash");
                if allow {
                    tokio::time::sleep(Duration::from_secs(360)).await;
                    BackendPermissionReply::Allow {
                        updated_input: Some(input),
                    }
                } else {
                    BackendPermissionReply::Deny {
                        message: "denied by broker".to_string(),
                    }
                }
            })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = BackendPermissionReply> + Send>,
                >
        });

        run_stdio_protocol(
            BufReader::new(app_stdout_read),
            app_stdin_write,
            "run tests".to_string(),
            tx,
            on_perm,
            zeal_agents::claude::DEFAULT_PERMISSION_TIMEOUT,
            CancellationToken::new(),
        )
        .await
        .expect("protocol ok");

        let resp_json = reply_handle.await.expect("reply join");
        assert_eq!(resp_json["type"], "control_response");
        assert_eq!(resp_json["response"]["subtype"], "success");
        assert_eq!(resp_json["response"]["request_id"], "req-bash-1");
        if allow {
            assert_eq!(resp_json["response"]["response"]["behavior"], "allow");
            assert_eq!(
                resp_json["response"]["response"]["updatedInput"]["command"],
                "cargo test"
            );
        } else {
            assert_eq!(resp_json["response"]["response"]["behavior"], "deny");
            assert_eq!(
                resp_json["response"]["response"]["message"],
                "denied by broker"
            );
        }

        let mut saw_completed = false;
        while let Some(ev) = rx.recv().await {
            if ev == BackendEvent::TurnCompleted {
                saw_completed = true;
            }
        }
        assert!(saw_completed);
    }
}

#[tokio::test]
async fn fails_closed_when_permission_callback_times_out_or_cancelled() {
    // 1. Timeout case: writes deny control_response and returns PermissionTimeout.
    {
        let (child_stdin_read, app_stdin_write) = tokio::io::duplex(8192);
        let (mut child_stdout_write, app_stdout_read) = tokio::io::duplex(8192);

        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(child_stdin_read).lines();
            let _prompt = reader.next_line().await.expect("prompt");
            child_stdout_write
                .write_all(
                    b"{\"type\":\"control_request\",\"request_id\":\"req-timeout\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",\"input\":{\"command\":\"rm -rf /\"}}}\n",
                )
                .await
                .expect("write");
            child_stdout_write.flush().await.expect("flush");
            let line = reader
                .next_line()
                .await
                .expect("read deny")
                .expect("line present");
            serde_json::from_str::<serde_json::Value>(&line).expect("json")
        });

        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let on_perm = Arc::new(|_q: BackendPermissionQuery| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                BackendPermissionReply::Allow {
                    updated_input: None,
                }
            })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = BackendPermissionReply> + Send>,
                >
        });

        let res = run_stdio_protocol(
            BufReader::new(app_stdout_read),
            app_stdin_write,
            "go".to_string(),
            tx,
            on_perm,
            Duration::from_millis(50),
            CancellationToken::new(),
        )
        .await;

        assert!(matches!(res, Err(AgentError::PermissionTimeout)));
        let deny_json = reader_task.await.expect("reader join");
        assert_eq!(deny_json["response"]["request_id"], "req-timeout");
        assert_eq!(deny_json["response"]["response"]["behavior"], "deny");
    }

    // 2. Cancel case: returns Cancelled promptly.
    {
        let (child_stdin_read, app_stdin_write) = tokio::io::duplex(8192);
        let (mut child_stdout_write, app_stdout_read) = tokio::io::duplex(8192);
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();

        tokio::spawn(async move {
            let mut reader = BufReader::new(child_stdin_read).lines();
            let _prompt = reader.next_line().await;
            let _ = child_stdout_write
                .write_all(
                    b"{\"type\":\"control_request\",\"request_id\":\"req-cancel\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Edit\",\"input\":{}}}\n",
                )
                .await;
            let _ = child_stdout_write.flush().await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            cancel_trigger.cancel();
        });

        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let on_perm = Arc::new(|_q: BackendPermissionQuery| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                BackendPermissionReply::Allow {
                    updated_input: None,
                }
            })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = BackendPermissionReply> + Send>,
                >
        });

        let res = run_stdio_protocol(
            BufReader::new(app_stdout_read),
            app_stdin_write,
            "go".to_string(),
            tx,
            on_perm,
            Duration::from_secs(5),
            cancel,
        )
        .await;

        assert!(matches!(res, Err(AgentError::Cancelled)));
    }
}

#[test]
fn build_claude_args_never_uses_bypass_and_scrubs_zeal_env() {
    let backend = ClaudeCodeBackend::new(ClaudeCodeConfig::default());
    let req = BackendTurnRequest {
        session_id: "s1".to_string(),
        workspace_root: PathBuf::from("."),
        prompt: "hello".to_string(),
        external_session_id: Some("claude-prev-99".to_string()),
        model: Some("sonnet".to_string()),
        effort: Some("high".to_string()),
        project_config_trusted: true,
        after_tool: None,
        sandbox_policy: None,
        protected_globs: Vec::new(),
        turn_seq: 0,
        allow_auto_compact: true,
        external_tools: None,
        attachments: Vec::new(),
        bridge_endpoint: None,
    };

    let args = backend.build_args(&req);
    for expected in [
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
        "manual",
        "--resume",
        "claude-prev-99",
        "--model",
        "sonnet",
        "--effort",
        "high",
    ] {
        assert!(
            args.iter().any(|a| a == expected),
            "missing arg `{expected}` in {args:?}"
        );
    }

    for forbidden in ["--dangerously-skip-permissions", "bypassPermissions"] {
        assert!(
            !args.iter().any(|a| a.contains(forbidden)),
            "forbidden arg `{forbidden}` found in {args:?}"
        );
    }
    assert!(!args.iter().any(|a| a == "--setting-sources"));
    assert!(!args.iter().any(|a| a == "--strict-mcp-config"));

    let env_vars = vec![
        ("PATH".to_string(), "C:\\bin".to_string()),
        ("ZEAL_STATE_DIR".to_string(), "C:\\secret".to_string()),
        ("zeal_control_token".to_string(), "tok".to_string()),
        ("HOME".to_string(), "C:\\Users\\demo".to_string()),
    ];
    let scrubbed = scrubbed_child_env(env_vars);
    assert!(scrubbed.iter().any(|(k, _)| k == "PATH"));
    assert!(scrubbed.iter().any(|(k, _)| k == "HOME"));
    assert!(
        !scrubbed
            .iter()
            .any(|(k, _)| k.to_ascii_uppercase().starts_with("ZEAL_"))
    );
}

#[test]
fn claude_isolates_untrusted_project_config_and_neutralizes_extra_args() {
    let cfg = ClaudeCodeConfig {
        extra_args: vec![
            "--setting-sources".to_string(),
            "project,local".to_string(),
            "--setting-sources=project".to_string(),
            "--settings".to_string(),
            "evil-settings.json".to_string(),
            "--settings=other-settings.json".to_string(),
            "--mcp-config".to_string(),
            "evil.json".to_string(),
            "--mcp-config=other.json".to_string(),
            "--max-turns".to_string(),
            "5".to_string(),
            "--".to_string(),
            "positional".to_string(),
        ],
        ..ClaudeCodeConfig::default()
    };
    let backend = ClaudeCodeBackend::new(cfg);

    let untrusted = BackendTurnRequest {
        session_id: "s1".to_string(),
        workspace_root: PathBuf::from("."),
        prompt: "hi".to_string(),
        external_session_id: None,
        model: None,
        effort: None,
        project_config_trusted: false,
        after_tool: None,
        sandbox_policy: None,
        protected_globs: Vec::new(),
        turn_seq: 0,
        allow_auto_compact: true,
        external_tools: None,
        attachments: Vec::new(),
        bridge_endpoint: None,
    };
    let args = backend.build_args(&untrusted);
    let max_turns_idx = args
        .iter()
        .position(|a| a == "--max-turns")
        .expect("unrelated extra_arg kept");
    let dash_dash_idx = args
        .iter()
        .position(|a| a == "--")
        .expect("double dash kept");
    let sources_idx = args
        .iter()
        .position(|a| a == "--setting-sources")
        .expect("isolation --setting-sources added");
    let strict_idx = args
        .iter()
        .position(|a| a == "--strict-mcp-config")
        .expect("isolation --strict-mcp-config added");
    assert!(
        sources_idx < max_turns_idx && strict_idx < max_turns_idx && strict_idx < dash_dash_idx,
        "isolation flags must come before extra_args and `--`: {args:?}"
    );
    assert_eq!(args.get(sources_idx + 1).map(String::as_str), Some("user"));
    assert!(strict_idx > sources_idx, "{args:?}");
    assert_eq!(
        args.iter()
            .filter(|a| a.starts_with("--setting-sources"))
            .count(),
        1,
        "extra_args --setting-sources must be stripped: {args:?}"
    );
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("--mcp-config") || a == "evil.json"),
        "extra_args --mcp-config must be stripped: {args:?}"
    );
    assert!(
        !args.iter().any(|a| {
            a == "--settings"
                || a.starts_with("--settings=")
                || a == "evil-settings.json"
                || a == "other-settings.json"
        }),
        "extra_args --settings must be stripped while restricted: {args:?}"
    );

    let trusted = BackendTurnRequest {
        project_config_trusted: true,
        ..untrusted
    };
    let trusted_args = backend.build_args(&trusted);
    assert!(!trusted_args.iter().any(|a| a == "--strict-mcp-config"));
    assert!(trusted_args.iter().any(|a| a == "project,local"));
    assert!(trusted_args.iter().any(|a| a == "--settings"));
    assert!(trusted_args.iter().any(|a| a == "evil-settings.json"));
}

#[tokio::test]
async fn claude_tool_summary_redacts_secret_crossing_truncation_boundary() {
    let secret = format!("sk-ant-{}", "m3".repeat(12));
    let cmd = format!("{} {secret}", "a".repeat(110));
    let line = serde_json::json!({
        "type": "assistant",
        "message": {
            "content": [{
                "type": "tool_use",
                "id": "tu_1",
                "name": "Bash",
                "input": { "command": cmd }
            }]
        }
    })
    .to_string();
    let result_line = r#"{"type":"result","subtype":"success","is_error":false}"#;

    let (_child_stdin_read, app_stdin_write) = tokio::io::duplex(8192);
    let (mut child_stdout_write, app_stdout_read) = tokio::io::duplex(8192);
    tokio::spawn(async move {
        child_stdout_write
            .write_all(format!("{line}\n{result_line}\n").as_bytes())
            .await
            .expect("write");
        let _ = child_stdout_write.shutdown().await;
    });

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::channel(16);
    let on_perm: zeal_agents::PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    run_stdio_protocol(
        BufReader::new(app_stdout_read),
        app_stdin_write,
        "hi".to_string(),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("protocol ok");

    let mut summary = None;
    while let Ok(ev) = ev_rx.try_recv() {
        if let BackendEvent::ToolCallStarted { input_summary, .. } = ev {
            summary = Some(input_summary);
        }
    }
    let summary = summary.expect("ToolCallStarted");
    assert!(
        !summary.contains(&secret) && !summary.contains("sk-ant-"),
        "secret leaked in Claude tool summary: {summary}"
    );
}

#[tokio::test]
async fn job_object_terminates_spawned_child_tree_on_drop() {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sleep");
        c.arg("30");
        c
    };

    let managed = ManagedChild::spawn(&mut cmd).expect("spawn managed child");
    let pid = managed.id().expect("child pid");
    assert!(pid > 0);
    drop(managed);

    // Wait briefly for OS termination and confirm the process is no longer alive.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if !process_is_alive(pid) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "child pid {pid} still alive after ManagedChild drop"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();
    output
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.contains(&pid.to_string())
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn process_is_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[tokio::test]
async fn premature_eof_and_error_result_fail_closed() {
    // 1. Truncated stream without `result` event returns Protocol error.
    {
        let (mut child_stdin_read, app_stdin_write) = tokio::io::duplex(4096);
        let (mut child_stdout_write, app_stdout_read) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut lines = BufReader::new(&mut child_stdin_read).lines();
            let _ = lines.next_line().await;
            let _ = child_stdout_write
                .write_all(
                    b"{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-trunc\"}\n",
                )
                .await;
            let _ = child_stdout_write.shutdown().await;
        });
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let on_perm = Arc::new(|_q: BackendPermissionQuery| {
            Box::pin(async {
                BackendPermissionReply::Deny {
                    message: "no".into(),
                }
            })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = BackendPermissionReply> + Send>,
                >
        });
        let res = run_stdio_protocol(
            BufReader::new(app_stdout_read),
            app_stdin_write,
            "hi".to_string(),
            tx,
            on_perm,
            Duration::from_secs(5),
            CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(res, Err(AgentError::Protocol(_))),
            "expected Protocol error on premature EOF, got {res:?}"
        );
    }

    // 2. `result` with `is_error: true` returns Protocol error instead of TurnCompleted.
    {
        let (mut child_stdin_read, app_stdin_write) = tokio::io::duplex(4096);
        let (mut child_stdout_write, app_stdout_read) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut lines = BufReader::new(&mut child_stdin_read).lines();
            let _ = lines.next_line().await;
            let _ = child_stdout_write
                .write_all(
                    b"{\"type\":\"result\",\"subtype\":\"error_during_execution\",\"is_error\":true,\"result\":\"API boom\"}\n",
                )
                .await;
            let _ = child_stdout_write.shutdown().await;
        });
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let on_perm = Arc::new(|_q: BackendPermissionQuery| {
            Box::pin(async {
                BackendPermissionReply::Deny {
                    message: "no".into(),
                }
            })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = BackendPermissionReply> + Send>,
                >
        });
        let res = run_stdio_protocol(
            BufReader::new(app_stdout_read),
            app_stdin_write,
            "hi".to_string(),
            tx,
            on_perm,
            Duration::from_secs(5),
            CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(res, Err(AgentError::Protocol(ref msg)) if msg.contains("API boom")),
            "expected Protocol error on is_error result, got {res:?}"
        );
    }
}

#[tokio::test]
async fn sandboxed_agent_process_applies_policy_and_fails_closed_on_invalid_root() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    let sbx_tmp = dir.path().join("sbx-tmp");
    std::fs::create_dir_all(&ws).expect("create ws");

    let bad_policy = zeal_sandbox::SandboxPolicy::for_workspace(
        zeal_protocol::SandboxMode::WorkspaceWrite,
        dir.path().join("missing-ws"),
        sbx_tmp.clone(),
    );
    let mut bad_cmd = tokio::process::Command::new(if cfg!(windows) { "cmd.exe" } else { "sh" });
    assert!(
        zeal_sandbox::SandboxRunner::spawn(&mut bad_cmd, &bad_policy).is_err(),
        "invalid policy must fail closed"
    );

    let mut policy = zeal_sandbox::SandboxPolicy::for_workspace(
        zeal_protocol::SandboxMode::WorkspaceWrite,
        ws.clone(),
        sbx_tmp.clone(),
    );
    policy.max_memory_bytes = Some(512 * 1024 * 1024);
    policy.max_processes = Some(16);

    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd.exe");
        c.args([
            "/D",
            "/C",
            "if defined ZEAL_AGENT_LEAK (echo LEAKED) else (echo CLEAN) & echo TEMP=%TEMP%",
        ]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.args([
            "-c",
            "[ -z \"$ZEAL_AGENT_LEAK\" ] && echo CLEAN || echo LEAKED; echo TEMP=$TEMP",
        ]);
        c
    };
    cmd.current_dir(&ws)
        .env("ZEAL_AGENT_LEAK", "token-secret")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = zeal_sandbox::SandboxRunner::spawn(&mut cmd, &policy).expect("spawn sandboxed");
    let mut stdout = child.child_mut().stdout.take().expect("stdout");
    let status = child.wait().await.expect("wait");
    assert!(status.success());
    let mut out = String::new();
    tokio::io::AsyncReadExt::read_to_string(&mut stdout, &mut out)
        .await
        .expect("read");
    assert!(out.contains("CLEAN"), "output: {out:?}");
    assert!(!out.contains("LEAKED"), "output: {out:?}");
    let clean_tmp = sbx_tmp.to_string_lossy();
    let expected_tmp = clean_tmp.strip_prefix(r"\\?\").unwrap_or(&clean_tmp);
    assert!(
        out.contains(expected_tmp),
        "expected TEMP={expected_tmp} in output: {out:?}"
    );
}

#[test]
fn claude_usage_without_input_is_unknown() {
    use zeal_agents::claude::{ParsedClaudeLine, parse_stream_line};

    let missing_input = r#"{"type":"result","subtype":"success","is_error":false,"usage":{"cache_read_input_tokens":20,"cache_creation_input_tokens":10,"output_tokens":15}}"#;
    let parsed = parse_stream_line(missing_input)
        .expect("parse ok")
        .expect("some line");
    assert_eq!(
        parsed,
        ParsedClaudeLine::Events(vec![
            BackendEvent::UsageUpdated {
                input_tokens: None,
                cached_tokens: Some(20),
                output_tokens: Some(15),
                cost_micros: None,
                context_window_tokens: None,
            },
            BackendEvent::TurnCompleted,
        ])
    );

    let with_cache_writes = r#"{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":100,"cache_read_input_tokens":20,"cache_creation_input_tokens":10,"output_tokens":15}}"#;
    let parsed = parse_stream_line(with_cache_writes)
        .expect("parse ok")
        .expect("some line");
    assert_eq!(
        parsed,
        ParsedClaudeLine::Events(vec![
            BackendEvent::UsageUpdated {
                input_tokens: Some(130),
                cached_tokens: Some(20),
                output_tokens: Some(15),
                cost_micros: None,
                context_window_tokens: None,
            },
            BackendEvent::TurnCompleted,
        ])
    );
}

#[test]
fn claude_reports_a_context_limit_only_when_its_models_agree() {
    use zeal_agents::claude::{ParsedClaudeLine, parse_stream_line};

    for (model_usage, expected) in [
        (
            r#"{"a":{"contextWindow":300000},"b":{"contextWindow":300000}}"#,
            Some(300_000),
        ),
        (
            r#"{"a":{"contextWindow":300000},"b":{"contextWindow":100000}}"#,
            None,
        ),
        (r#"{"a":{"contextWindow":300000},"b":{}}"#, None),
        (r#"{}"#, None),
    ] {
        let line = format!(
            r#"{{"type":"result","subtype":"success","is_error":false,"usage":{{}},"modelUsage":{model_usage}}}"#
        );
        let Ok(Some(ParsedClaudeLine::Events(events))) = parse_stream_line(&line) else {
            panic!("no events for {model_usage}");
        };
        assert!(
            matches!(
                events[0],
                BackendEvent::UsageUpdated { context_window_tokens, .. }
                    if context_window_tokens == expected
            ),
            "{model_usage}: {:?}",
            events[0]
        );
    }
}

#[test]
fn claude_reports_only_a_limit_that_stops_the_user() {
    use zeal_agents::claude::{ParsedClaudeLine, parse_stream_line};

    let line = |info: &str| {
        let line = format!(r#"{{"type":"rate_limit_event","rate_limit_info":{info}}}"#);
        parse_stream_line(&line).expect("parse ok").expect("line")
    };
    assert_eq!(
        line(r#"{"status":"rejected","resetsAt":1760000500,"rateLimitType":"five_hour"}"#),
        ParsedClaudeLine::Events(vec![BackendEvent::RateLimitHit {
            reset_at_unix: Some(1_760_000_500),
            message: "Claude usage limit reached".to_string(),
        }])
    );
    for info in [
        r#"{"status":"allowed","resetsAt":1760000500}"#,
        r#"{"status":"allowed_warning","utilization":0.9}"#,
        r#"{"status":"rejected","isUsingOverage":true}"#,
        "null",
    ] {
        assert_eq!(line(info), ParsedClaudeLine::Ignored, "{info}");
    }
}

#[test]
fn claude_normalizes_search_edit_and_error_tool_results_with_full_output() {
    use zeal_agents::claude::{ParsedClaudeLine, parse_stream_line};
    use zeal_protocol::ToolCallStatus;

    let search_line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu_grep","name":"Grep","input":{"pattern":"ToolCallStatus","path":"crates/"}}]}}"#;
    let ParsedClaudeLine::Events(evs) = parse_stream_line(search_line).unwrap().unwrap() else {
        panic!("expected events");
    };
    assert!(matches!(
        &evs[0],
        BackendEvent::ToolCallStarted {
            call_id,
            tool_name,
            target: Some(t),
            ..
        } if call_id == "tu_grep" && tool_name == "Grep" && t == "ToolCallStatus in crates/"
    ));

    let err_result = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu_grep","is_error":true,"content":[{"type":"text","text":"line 1 error"},{"type":"text","text":"line 2 detail"}]}]}}"#;
    let ParsedClaudeLine::Events(res_evs) = parse_stream_line(err_result).unwrap().unwrap() else {
        panic!("expected events");
    };
    assert!(matches!(
        &res_evs[0],
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error: true,
            status: ToolCallStatus::Failed,
            output: Some(out),
            ..
        } if call_id == "tu_grep" && out == "line 1 error\nline 2 detail"
    ));
}

#[test]
fn claude_places_bridge_mcp_config_before_double_dash_in_trusted_and_restricted_modes() {
    use zeal_agents::BridgeEndpointConfig;

    for trusted in [true, false] {
        let backend = ClaudeCodeBackend::new(ClaudeCodeConfig {
            extra_args: vec!["--".to_string(), "positional".to_string()],
            ..ClaudeCodeConfig::default()
        });
        let req = BackendTurnRequest {
            session_id: "sess-bridge".to_string(),
            workspace_root: PathBuf::from("C:\\repo"),
            prompt: "hi".to_string(),
            external_session_id: None,
            model: None,
            effort: None,
            project_config_trusted: trusted,
            after_tool: None,
            sandbox_policy: None,
            protected_globs: Vec::new(),
            turn_seq: 0,
            allow_auto_compact: false,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint: Some(BridgeEndpointConfig {
                url: "http://127.0.0.1:41234/mcp".to_string(),
                bearer_token: "tok".to_string(),
            }),
        };
        let cfg_path = PathBuf::from("C:\\tmp\\claude-bridge.json");
        let args = backend.build_args_with_bridge(&req, Some(&cfg_path));
        let mcp_idx = args
            .iter()
            .position(|a| a == "--mcp-config")
            .expect("--mcp-config present");
        let dd_idx = args.iter().position(|a| a == "--").expect("-- present");
        assert!(
            mcp_idx + 1 < dd_idx,
            "trusted={trusted}: --mcp-config <path> must precede '--', got {args:?}"
        );
        assert_eq!(args[mcp_idx + 1], cfg_path.to_string_lossy());
    }
}

#[tokio::test]
async fn claude_refuses_bridge_token_without_sandbox_policy() {
    use zeal_agents::{AgentBackend, BridgeEndpointConfig};

    let backend = ClaudeCodeBackend::new(ClaudeCodeConfig::default());
    let req = BackendTurnRequest {
        session_id: "sess-nosbx".to_string(),
        workspace_root: PathBuf::from("C:\\repo"),
        prompt: "hi".to_string(),
        external_session_id: None,
        model: None,
        effort: None,
        project_config_trusted: false,
        after_tool: None,
        sandbox_policy: None,
        protected_globs: Vec::new(),
        turn_seq: 0,
        allow_auto_compact: false,
        external_tools: None,
        attachments: Vec::new(),
        bridge_endpoint: Some(BridgeEndpointConfig {
            url: "http://127.0.0.1:41234/mcp".to_string(),
            bearer_token: "secret".to_string(),
        }),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let on_perm = Arc::new(|_q: BackendPermissionQuery| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
            as std::pin::Pin<Box<dyn std::future::Future<Output = BackendPermissionReply> + Send>>
    });
    let res = backend
        .run_turn(req, tx, on_perm, None, CancellationToken::new())
        .await;
    assert!(
        matches!(res, Err(AgentError::SpawnFailed(_))),
        "expected SpawnFailed without sandbox_policy, got {res:?}"
    );
}

#[test]
fn claude_todowrite_emits_structured_plan_updated() {
    use zeal_agents::claude::{ParsedClaudeLine, parse_stream_line};
    use zeal_protocol::PlanEntryStatus;

    let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu_todo","name":"TodoWrite","input":{"todos":[{"content":"Audit store","status":"completed"},{"content":"Wire UI","status":"in_progress","activeForm":"Wiring UI"},{"content":"Verify","status":"pending"}]}}]}}"#;
    let ParsedClaudeLine::Events(evs) = parse_stream_line(line).unwrap().unwrap() else {
        panic!("expected events");
    };
    assert!(matches!(
        &evs[0],
        BackendEvent::ToolCallStarted { tool_name, .. } if tool_name == "TodoWrite"
    ));
    let BackendEvent::PlanUpdated {
        explanation,
        entries,
    } = &evs[1]
    else {
        panic!("expected PlanUpdated, got {:?}", evs[1]);
    };
    assert_eq!(explanation, &None);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].status, PlanEntryStatus::Completed);
    assert_eq!(entries[1].status, PlanEntryStatus::InProgress);
    assert_eq!(entries[1].active_form.as_deref(), Some("Wiring UI"));
    assert_eq!(entries[2].status, PlanEntryStatus::Pending);
}

#[test]
fn claude_reports_only_the_model_of_the_main_conversation() {
    use zeal_agents::claude::{ParsedClaudeLine, parse_stream_line};

    let cases: &[(&str, &str, Option<&str>)] = &[
        (
            "system init must never report a model",
            r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-opus-4-6"}"#,
            None,
        ),
        (
            "subagent via parent_tool_use_id is skipped",
            r#"{"type":"assistant","parent_tool_use_id":"toolu_sub","message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":"sub"}]}}"#,
            None,
        ),
        (
            "subagent via agent_id is skipped",
            r#"{"type":"stream_event","agent_id":"agent_1","event":{"type":"message_start","message":{"model":"claude-haiku-4-5"}}}"#,
            None,
        ),
        (
            "synthetic CLI error model is skipped",
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"err"}]}}"#,
            None,
        ),
        (
            "missing model is ignored on text-only assistant",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
            None,
        ),
        (
            "main conversation message_start reports model",
            r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start","message":{"model":"claude-opus-4-6"}}}"#,
            Some("claude-opus-4-6"),
        ),
        (
            "mid-turn change in assistant reports new model",
            r#"{"type":"assistant","message":{"model":"claude-sonnet-4-6","content":[{"type":"text","text":"fallback"}]}}"#,
            Some("claude-sonnet-4-6"),
        ),
    ];

    for (label, line, expected_model) in cases {
        let parsed = parse_stream_line(line).expect(label).expect(label);
        let reported = match parsed {
            ParsedClaudeLine::Events(evs) => evs.into_iter().find_map(|ev| match ev {
                BackendEvent::ModelReported(m) => Some(m),
                _ => None,
            }),
            _ => None,
        };
        assert_eq!(reported.as_deref(), *expected_model, "case: {label}");
    }
}

#[test]
fn build_args_forwards_model_unchanged_or_omits_when_empty() {
    let backend = ClaudeCodeBackend::new(ClaudeCodeConfig::default());
    let cases: &[(&str, Option<&str>, Option<&str>)] = &[
        ("alias opus", Some("opus"), Some("opus")),
        ("explicit default", Some("default"), Some("default")),
        ("context variant", Some("sonnet[1m]"), Some("sonnet[1m]")),
        (
            "unknown future id",
            Some("claude-future-9"),
            Some("claude-future-9"),
        ),
        ("none omits flag", None, None),
        ("empty omits flag", Some(""), None),
    ];

    for (label, input, expected) in cases {
        let req = BackendTurnRequest {
            session_id: "s1".to_string(),
            workspace_root: PathBuf::from("."),
            prompt: "hi".to_string(),
            external_session_id: None,
            model: input.map(str::to_string),
            effort: None,
            project_config_trusted: true,
            after_tool: None,
            sandbox_policy: None,
            protected_globs: Vec::new(),
            turn_seq: 1,
            allow_auto_compact: false,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint: None,
        };
        let args = backend.build_args(&req);
        let model_flags: Vec<usize> = args
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (a == "--model").then_some(i))
            .collect();
        match expected {
            Some(val) => {
                assert_eq!(model_flags.len(), 1, "case: {label}");
                assert_eq!(args[model_flags[0] + 1], *val, "case: {label}");
            }
            None => {
                assert!(model_flags.is_empty(), "case: {label}");
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn claude_bounds_startup_without_timing_out_active_work_or_permission() {
    use zeal_agents::claude::run_stdio_protocol_with_timeouts;

    let startup_timeout = Duration::from_millis(120);

    // 1. Silent before first output line times out cleanly.
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, _server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let mut line = String::new();
        let _ = reader.read_line(&mut line).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    let (ev_tx, _ev_rx) = mpsc::channel(8);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let err = run_stdio_protocol_with_timeouts(
        BufReader::new(client_read),
        client_write,
        "hello".to_string(),
        ev_tx,
        on_perm,
        zeal_agents::claude::DEFAULT_PERMISSION_TIMEOUT,
        startup_timeout,
        CancellationToken::new(),
    )
    .await
    .expect_err("silent Claude startup must time out");
    mock.abort();
    assert!(
        err.to_string().contains("timed out during startup"),
        "unexpected error: {err}"
    );

    // 2. Once first line arrives, long active work pause and long permission wait succeed.
    let (client_io2, server_io2) = tokio::io::duplex(32 * 1024);
    let (server_read2, mut server_write2) = tokio::io::split(server_io2);
    let (client_read2, client_write2) = tokio::io::split(client_io2);
    let mock2 = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read2);
        let mut line = String::new();
        let _ = reader.read_line(&mut line).await;
        server_write2
            .write_all(b"{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\"}\n")
            .await
            .unwrap();
        // Long active work pause (60s >> 120ms startup_timeout).
        tokio::time::sleep(Duration::from_secs(60)).await;
        server_write2
            .write_all(b"{\"type\":\"control_request\",\"request_id\":\"perm-1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",\"input\":{\"command\":\"cargo test\"}}}\n")
            .await
            .unwrap();
        line.clear();
        let _ = reader.read_line(&mut line).await;
        server_write2
            .write_all(b"{\"type\":\"result\",\"subtype\":\"success\"}\n")
            .await
            .unwrap();
    });
    let on_perm2: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });
    let (ev_tx2, _ev_rx2) = mpsc::channel(16);
    run_stdio_protocol_with_timeouts(
        BufReader::new(client_read2),
        client_write2,
        "hello".to_string(),
        ev_tx2,
        on_perm2,
        zeal_agents::claude::DEFAULT_PERMISSION_TIMEOUT,
        startup_timeout,
        CancellationToken::new(),
    )
    .await
    .expect("active work and permission wait must not hit startup timeout");
    mock2.await.expect("mock2");
}

#[tokio::test]
async fn claude_cancels_on_blocked_prompt_write_and_recovers_from_silent_or_lingering_child() {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::AsyncWrite;
    use zeal_agents::AgentBackend;
    use zeal_agents::claude::run_stdio_protocol_with_timeouts;

    struct PendingWriter(Option<CancellationToken>);
    impl AsyncWrite for PendingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if let Some(cancel) = &self.0 {
                cancel.cancel();
            }
            Poll::Pending
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }
        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    // 1. Blocked prompt write cancels promptly.
    let (_client_io, server_io) = tokio::io::duplex(1024);
    let cancel = CancellationToken::new();
    let (ev_tx, _ev_rx) = mpsc::channel(8);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t0 = tokio::time::Instant::now();
    let err = run_stdio_protocol_with_timeouts(
        BufReader::new(server_io),
        PendingWriter(Some(cancel.clone())),
        "hello".to_string(),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        Duration::from_secs(5),
        cancel,
    )
    .await
    .expect_err("expected cancel on blocked write");
    assert!(matches!(err, AgentError::Cancelled), "got {err:?}");
    assert!(t0.elapsed() < Duration::from_secs(2));

    // 2. Blocked prompt write without cancel times out instead of hanging.
    let (_client_io2, server_io2) = tokio::io::duplex(1024);
    let (ev_tx2, _ev_rx2) = mpsc::channel(8);
    let on_perm2: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let err2 = run_stdio_protocol_with_timeouts(
        BufReader::new(server_io2),
        PendingWriter(None),
        "hello".to_string(),
        ev_tx2,
        on_perm2,
        Duration::from_secs(5),
        Duration::from_millis(80),
        CancellationToken::new(),
    )
    .await
    .expect_err("expected prompt write timeout");
    assert!(
        err2.to_string().contains("timed out writing prompt"),
        "got {err2}"
    );

    // 3. Controlled silent child process times out and cleans up promptly.
    let dir = tempfile::TempDir::new().expect("tempdir");
    #[cfg(windows)]
    let silent_script = {
        let p = dir.path().join("silent_claude.cmd");
        std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").expect("write");
        p
    };
    #[cfg(not(windows))]
    let silent_script = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("silent_claude.sh");
        std::fs::write(&p, "#!/bin/sh\nsleep 30\n").expect("write");
        let mut perms = std::fs::metadata(&p).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).expect("chmod");
        p
    };
    let req = BackendTurnRequest {
        session_id: "s-silent".to_string(),
        workspace_root: dir.path().to_path_buf(),
        prompt: "hi".to_string(),
        external_session_id: None,
        model: None,
        effort: None,
        project_config_trusted: true,
        after_tool: None,
        sandbox_policy: None,
        protected_globs: Vec::new(),
        turn_seq: 1,
        allow_auto_compact: false,
        external_tools: None,
        attachments: Vec::new(),
        bridge_endpoint: None,
    };
    let backend = ClaudeCodeBackend::new(ClaudeCodeConfig {
        binary: silent_script,
        startup_timeout: Duration::from_millis(150),
        ..ClaudeCodeConfig::default()
    });
    let (ev_tx3, _ev_rx3) = mpsc::channel(8);
    let on_perm3: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t1 = tokio::time::Instant::now();
    let err3 = backend
        .run_turn(
            req.clone(),
            ev_tx3,
            on_perm3,
            None,
            CancellationToken::new(),
        )
        .await
        .expect_err("silent Claude child must time out");
    assert!(
        err3.to_string().contains("timed out during startup"),
        "got {err3}"
    );
    assert!(t1.elapsed() < Duration::from_secs(5));

    // 4. Child emits result then lingers forever: wait is bounded and returns Ok(()).
    #[cfg(windows)]
    let linger_script = {
        let p = dir.path().join("linger_claude.cmd");
        std::fs::write(
            &p,
            "@echo off\r\necho {\"type\":\"result\",\"subtype\":\"success\"}\r\nping -n 30 127.0.0.1 >nul\r\n",
        )
        .expect("write");
        p
    };
    #[cfg(not(windows))]
    let linger_script = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("linger_claude.sh");
        std::fs::write(
            &p,
            "#!/bin/sh\necho '{\"type\":\"result\",\"subtype\":\"success\"}'\nsleep 30\n",
        )
        .expect("write");
        let mut perms = std::fs::metadata(&p).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).expect("chmod");
        p
    };
    let linger_backend = ClaudeCodeBackend::new(ClaudeCodeConfig {
        binary: linger_script,
        startup_timeout: Duration::from_secs(5),
        ..ClaudeCodeConfig::default()
    });
    let (ev_tx4, _ev_rx4) = mpsc::channel(8);
    let on_perm4: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t2 = tokio::time::Instant::now();
    linger_backend
        .run_turn(req, ev_tx4, on_perm4, None, CancellationToken::new())
        .await
        .expect("lingering child after result must return Ok cleanly");
    assert!(
        t2.elapsed() < Duration::from_secs(6),
        "lingering child wait took {:?}",
        t2.elapsed()
    );
}
