use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::codex::run_jsonrpc_protocol;
use zeal_agents::{
    AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply, BackendTurnRequest,
    CodexBackend, CodexConfig, PermissionCallback,
};

fn sample_req(ext_id: Option<&str>) -> BackendTurnRequest {
    BackendTurnRequest {
        session_id: "sess-codex".to_string(),
        workspace_root: PathBuf::from("C:\\repo"),
        prompt: "run tests".to_string(),
        external_session_id: ext_id.map(str::to_string),
        model: Some("codex-1".to_string()),
        effort: None,
        project_config_trusted: true,
        after_tool: None,
        sandbox_policy: None,
        protected_globs: Vec::new(),
        turn_seq: 0,
        allow_auto_compact: true,
        external_tools: None,
        attachments: Vec::new(),
        bridge_endpoint: None,
    }
}

fn read_fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name);
    std::fs::read_to_string(&path).expect("read fixture")
}

async fn read_json_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Option<Value> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await.ok()?;
    if n == 0 {
        return None;
    }
    serde_json::from_str(line.trim()).ok()
}

#[tokio::test]
async fn parses_recorded_codex_streaming_turn_and_ignores_unknown_notifications() {
    let fixture = read_fixture("codex_streaming_turn.ndjson");
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let sent_messages = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sent_clone = Arc::clone(&sent_messages);

    let mock_server = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let lines: Vec<&str> = fixture.lines().collect();
        // 1. Expect initialize -> respond line 0
        if let Some(msg) = read_json_line(&mut reader).await {
            sent_clone.lock().expect("lock").push(msg);
        }
        server_write
            .write_all(format!("{}\n", lines[0]).as_bytes())
            .await
            .expect("write init resp");
        // 2. Expect initialized notification
        if let Some(msg) = read_json_line(&mut reader).await {
            sent_clone.lock().expect("lock").push(msg);
        }
        // 3. Expect thread/start -> respond line 1
        if let Some(msg) = read_json_line(&mut reader).await {
            sent_clone.lock().expect("lock").push(msg);
        }
        server_write
            .write_all(format!("{}\n", lines[1]).as_bytes())
            .await
            .expect("write thread resp");
        // 4. Expect turn/start -> respond with rest of fixture
        if let Some(msg) = read_json_line(&mut reader).await {
            sent_clone.lock().expect("lock").push(msg);
        }
        for line in &lines[2..] {
            server_write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .expect("write stream line");
        }
        let _ = server_write.shutdown().await;
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });

    run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("protocol ok");
    mock_server.await.expect("mock server");

    let sent = sent_messages.lock().expect("lock").clone();
    assert_eq!(
        sent[0].get("method").and_then(Value::as_str),
        Some("initialize")
    );
    assert_eq!(
        sent[1].get("method").and_then(Value::as_str),
        Some("initialized")
    );
    assert_eq!(
        sent[2].get("method").and_then(Value::as_str),
        Some("thread/start")
    );
    assert_eq!(
        sent[2]
            .pointer("/params/approvalPolicy")
            .and_then(Value::as_str),
        Some("on-request")
    );
    assert_eq!(
        sent[2].pointer("/params/sandbox").and_then(Value::as_str),
        Some("read-only")
    );
    assert_ne!(
        sent[2]
            .pointer("/params/approvalPolicy")
            .and_then(Value::as_str),
        Some("never")
    );
    assert_eq!(
        sent[3].get("method").and_then(Value::as_str),
        Some("turn/start")
    );

    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        events.push(ev);
    }
    assert!(events.contains(&BackendEvent::ExternalSessionId("thr_123".into())));
    let model_pos = events
        .iter()
        .position(|e| e == &BackendEvent::ModelReported("gpt-5.4".into()))
        .expect("expected ModelReported(gpt-5.4)");
    let thinking_pos = events
        .iter()
        .position(|e| e == &BackendEvent::ThinkingDelta("Inspecting repo layout".into()))
        .expect("expected ThinkingDelta");
    assert!(
        model_pos < thinking_pos,
        "ModelReported must precede the first output delta"
    );
    assert!(events.iter().any(|e| matches!(e, BackendEvent::ToolCallStarted { call_id, tool_name, .. } if call_id == "cmd_1" && tool_name == "Bash")));
    assert!(events.iter().any(|e| matches!(e, BackendEvent::ToolCallOutput { call_id, chunk, .. } if call_id == "cmd_1" && chunk.contains("running 4 tests"))));
    assert!(events.iter().any(|e| matches!(e, BackendEvent::ToolCallCompleted { call_id, is_error: false, .. } if call_id == "cmd_1")));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallStarted {
            call_id,
            tool_name,
            input_summary,
            ..
        } if call_id == "mcp_1"
            && tool_name == "mcp__github__list_issues"
            && input_summary == "{\"state\":\"open\"}"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error: true,
            status: zeal_protocol::ToolCallStatus::Failed,
            summary,
            output: Some(out),
            ..
        } if call_id == "mcp_1" && summary == "not found" && out == "not found"
    )));
    assert!(events.contains(&BackendEvent::TokenDelta("All tests ".into())));
    assert!(events.contains(&BackendEvent::TokenDelta("passed.".into())));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::UsageUpdated {
            input_tokens: Some(200),
            cached_tokens: Some(50),
            output_tokens: Some(40),
            context_window_tokens: Some(272_000),
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::RateLimitHit {
            reset_at_unix: Some(1_760_000_000),
            ..
        }
    )));
    assert_eq!(events.last(), Some(&BackendEvent::TurnCompleted));
}

#[tokio::test]
async fn resumes_existing_codex_thread_when_external_session_id_set() {
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let thread_method = Arc::new(Mutex::new(None::<Value>));
    let captured = Arc::clone(&thread_method);

    let mock_server = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await; // initialize
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("init");
        let _ = read_json_line(&mut reader).await; // initialized
        let thread_req = read_json_line(&mut reader).await; // thread/resume
        *captured.lock().expect("lock") = thread_req;
        let stale = b"{\"method\":\"thread/tokenUsage/updated\",\"params\":{\"turnId\":\"old\",\"tokenUsage\":{\"last\":{\"inputTokens\":24000}}}}\n";
        server_write.write_all(stale).await.unwrap();
        server_write
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"thr_123\"}}}\n",
            )
            .await
            .expect("resume resp");
        let _ = read_json_line(&mut reader).await; // turn/start
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"t1\"}}}\n")
            .await
            .expect("turn resp");
        server_write.write_all(stale).await.unwrap();
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{}}\n")
            .await
            .expect("completed");
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(Some("thr_123")),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("resume ok");
    mock_server.await.expect("mock");

    while let Some(event) = ev_rx.recv().await {
        assert!(!matches!(event, BackendEvent::UsageUpdated { .. }));
    }
    let req = thread_method
        .lock()
        .expect("lock")
        .clone()
        .expect("thread req");
    assert_eq!(
        req.get("method").and_then(Value::as_str),
        Some("thread/resume")
    );
    assert_eq!(
        req.pointer("/params/threadId").and_then(Value::as_str),
        Some("thr_123")
    );
    assert_eq!(
        req.pointer("/params/sandbox").and_then(Value::as_str),
        Some("read-only")
    );
}

#[tokio::test(start_paused = true)]
async fn routes_command_and_file_approvals_and_writes_jsonrpc_decisions() {
    let fixture = read_fixture("codex_approval_turn.ndjson");
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let approval_replies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let replies_clone = Arc::clone(&approval_replies);

    let mock_server = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let lines: Vec<&str> = fixture.lines().collect();
        let _ = read_json_line(&mut reader).await; // initialize
        server_write
            .write_all(format!("{}\n", lines[0]).as_bytes())
            .await
            .expect("w0");
        let _ = read_json_line(&mut reader).await; // initialized
        let _ = read_json_line(&mut reader).await; // thread/start
        server_write
            .write_all(format!("{}\n", lines[1]).as_bytes())
            .await
            .expect("w1");
        let _ = read_json_line(&mut reader).await; // turn/start
        server_write
            .write_all(format!("{}\n", lines[2]).as_bytes())
            .await
            .expect("w2");
        // Send command approval request (id 900)
        server_write
            .write_all(format!("{}\n", lines[3]).as_bytes())
            .await
            .expect("w3");
        if let Some(reply) = read_json_line(&mut reader).await {
            replies_clone.lock().expect("lock").push(reply);
        }
        // Send file change approval request (id 901)
        server_write
            .write_all(format!("{}\n", lines[4]).as_bytes())
            .await
            .expect("w4");
        if let Some(reply) = read_json_line(&mut reader).await {
            replies_clone.lock().expect("lock").push(reply);
        }
        // Finish turn
        for line in &lines[5..] {
            server_write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .expect("w rest");
        }
    });

    let queries = Arc::new(Mutex::new(Vec::<BackendPermissionQuery>::new()));
    let q_clone = Arc::clone(&queries);
    let on_perm: PermissionCallback = Arc::new(move |q| {
        q_clone.lock().expect("lock").push(q.clone());
        Box::pin(async move {
            if q.tool_name == "Bash" {
                tokio::time::sleep(Duration::from_secs(360)).await;
                BackendPermissionReply::Allow {
                    updated_input: None,
                }
            } else {
                BackendPermissionReply::Deny {
                    message: "protected path".into(),
                }
            }
        })
    });

    let (ev_tx, _ev_rx) = mpsc::channel(32);
    run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        zeal_agents::codex::DEFAULT_PERMISSION_TIMEOUT,
        CancellationToken::new(),
    )
    .await
    .expect("approval turn ok");
    mock_server.await.expect("mock");

    let qs = queries.lock().expect("lock");
    assert_eq!(qs.len(), 2);
    assert_eq!(qs[0].tool_name, "Bash");
    assert_eq!(
        qs[0].input.get("command").and_then(Value::as_str),
        Some("cargo test")
    );
    assert_eq!(qs[1].tool_name, "Edit");
    assert_eq!(
        qs[1]
            .input
            .get("paths")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );

    let replies = approval_replies.lock().expect("lock");
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].get("id").and_then(Value::as_i64), Some(900));
    assert_eq!(
        replies[0]
            .pointer("/result/decision")
            .and_then(Value::as_str),
        Some("accept")
    );
    assert_eq!(replies[1].get("id").and_then(Value::as_i64), Some(901));
    assert_eq!(
        replies[1]
            .pointer("/result/decision")
            .and_then(Value::as_str),
        Some("decline")
    );
}

#[tokio::test]
async fn fails_closed_on_codex_approval_timeout_or_cancel() {
    // 1. Timeout declines cleanly
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let timeout_reply = Arc::new(Mutex::new(None::<Value>));
    let tr_clone = Arc::clone(&timeout_reply);
    let server1 = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t\"}}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u\"}}}\n")
            .await
            .expect("w");
        server_write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"item/commandExecution/requestApproval\",\"params\":{\"command\":\"rm -rf /\"}}\n").await.expect("w");
        *tr_clone.lock().expect("lock") = read_json_line(&mut reader).await;
    });

    let slow_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });
    let (ev_tx, _ev_rx) = mpsc::channel(16);
    let err = run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        slow_perm,
        Duration::from_millis(80),
        CancellationToken::new(),
    )
    .await
    .expect_err("expected timeout");
    server1.await.expect("server1");
    assert!(matches!(err, AgentError::PermissionTimeout), "got {err:?}");
    let reply = timeout_reply.lock().expect("lock").clone().expect("reply");
    assert_eq!(reply.get("id").and_then(Value::as_i64), Some(77));
    assert_eq!(
        reply.pointer("/result/decision").and_then(Value::as_str),
        Some("decline")
    );

    // 2. Cancel declines and sends turn/interrupt
    let (client_io2, server_io2) = tokio::io::duplex(32 * 1024);
    let (server_read2, mut server_write2) = tokio::io::split(server_io2);
    let (client_read2, client_write2) = tokio::io::split(client_io2);

    let cancel_msgs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let cm_clone = Arc::clone(&cancel_msgs);
    let server2 = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read2);
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t\"}}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u2\"}}}\n")
            .await
            .expect("w");
        server_write2.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":88,\"method\":\"item/commandExecution/requestApproval\",\"params\":{\"command\":\"sleep 10\"}}\n").await.expect("w");
        while let Some(msg) = read_json_line(&mut reader).await {
            cm_clone.lock().expect("lock").push(msg);
        }
    });

    let cancel = CancellationToken::new();
    let cancel_soon = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        cancel_soon.cancel();
    });
    let slow_perm2: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });
    let (ev_tx2, _ev_rx2) = mpsc::channel(16);
    let err2 = run_jsonrpc_protocol(
        BufReader::new(client_read2),
        client_write2,
        sample_req(None),
        ev_tx2,
        slow_perm2,
        Duration::from_secs(5),
        cancel,
    )
    .await
    .expect_err("expected cancelled");
    server2.await.expect("server2");
    assert!(matches!(err2, AgentError::Cancelled), "got {err2:?}");
    let msgs = cancel_msgs.lock().expect("lock");
    assert!(
        msgs.iter()
            .any(|m| m.get("id").and_then(Value::as_i64) == Some(88)
                && m.pointer("/result/decision").and_then(Value::as_str) == Some("decline"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("turn/interrupt"))
    );
}

#[test]
fn build_codex_args_uses_app_server_without_bypass() {
    let backend = CodexBackend::new(CodexConfig::default());
    let req = sample_req(None);
    let args = backend.build_args(&req).expect("trusted args");
    assert_eq!(args.first().map(String::as_str), Some("app-server"));
    assert!(!args.iter().any(|a| a.contains("dangerously-bypass")));
    assert!(!args.iter().any(|a| a == "never"));
    assert!(!args.iter().any(|a| a == "-c"));
}

#[test]
fn codex_extra_args_allow_only_harmless_model_settings() {
    let build = |extra: &[&str]| {
        CodexBackend::new(CodexConfig {
            extra_args: extra.iter().map(|arg| (*arg).to_string()).collect(),
            ..CodexConfig::default()
        })
        .build_args(&sample_req(None))
    };

    let allowed = [
        "-c",
        "model=gpt-5",
        "--config",
        "model_reasoning_effort=\"high\"",
        "--config=service_tier=\"flex\"",
        "-cmodel_verbosity=low",
        "-c= model_provider = \"proxy\"",
        "--strict-config",
    ];
    let args = build(&allowed).expect("harmless settings");
    assert_eq!(args[1..], allowed);

    // Each could decide approvals, start a program, or open another control channel.
    let refused: &[&[&str]] = &[
        &["--dangerously-bypass-approvals-and-sandbox"],
        &["--yolo"],
        &["--listen", "ws://127.0.0.1:1"],
        &["--listen=ws://127.0.0.1:1"],
        &["--enable", "guardian_approval"],
        &["--profile", "yolo"],
        &["proxy"],
        &["--"],
        &["-c", "approval_policy=never"],
        &["-capproval_policy=never"],
        &["-c=approvals_reviewer=auto_review"],
        &["--config=sandbox_mode=danger-full-access"],
        &["--config", " \"sandbox_mode\" =danger-full-access"],
        &["-c", "mcp_servers.x.command=evil"],
        &["-c", "notify=[\"evil\"]"],
        &["-c", "hooks={}"],
        &["-c", "profile=yolo"],
        &["-c", "projects={'/x'={trust_level='trusted'}}"],
        &["-c", "model"],
        &["-c"],
        // A value that looks like a flag is still the value of `-c`.
        &["-c", "--strict-config"],
        &["-c", "model=gpt-5", "-c", "approval_policy=never"],
    ];
    for extra in refused {
        assert!(build(extra).is_err(), "must refuse {extra:?}");
    }

    let err = build(&["-c", "model_providers.x.http_headers.Key=hunter2"])
        .expect_err("refused")
        .to_string();
    assert!(
        err.contains("[codex] extra_args") && err.contains("model_providers.x"),
        "{err}"
    );
    assert!(!err.contains("hunter2"), "values can be secrets: {err}");
}

#[test]
fn codex_isolates_untrusted_workspace_and_git_root_with_valid_toml_after_extra_args() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let repo = dir.path().join("O'Brien's repo cafÃ©");
    let mid = repo.join("packages");
    let sub = mid.join("sub dir");
    std::fs::create_dir_all(repo.join(".git")).expect("git");
    std::fs::create_dir_all(&sub).expect("sub");

    let cfg = CodexConfig {
        extra_args: vec![
            "-c".to_string(),
            "model_reasoning_effort=\"high\"".to_string(),
        ],
        ..CodexConfig::default()
    };
    let backend = CodexBackend::new(cfg);

    let untrusted = BackendTurnRequest {
        session_id: "s1".to_string(),
        workspace_root: sub.clone(),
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
    let args = backend.build_args(&untrusted).expect("untrusted args");
    assert_eq!(args.first().map(String::as_str), Some("app-server"));
    let effort_idx = args
        .iter()
        .position(|a| a.contains("model_reasoning_effort"))
        .expect("unrelated -c kept");
    let c_idx = args
        .iter()
        .rposition(|a| a == "-c")
        .expect("isolation -c present");
    assert!(
        c_idx > effort_idx,
        "isolation must come after extra_args: {args:?}"
    );
    let override_str = args.get(c_idx + 1).expect("override value");
    assert!(
        !override_str.contains(r"\\?\"),
        "must strip verbatim prefix: {override_str}"
    );

    let parsed: toml::Table = toml::from_str(override_str)
        .unwrap_or_else(|err| panic!("invalid TOML override {override_str:?}: {err}"));
    let projects = parsed
        .get("projects")
        .and_then(toml::Value::as_table)
        .expect("projects table");

    let canonical_plain = |p: &std::path::Path| -> String {
        let c = std::fs::canonicalize(p).expect("canon");
        zeal_agents::codex::strip_windows_verbatim_prefix(&c.to_string_lossy())
    };
    let ws_key = canonical_plain(&sub);
    let mid_key = canonical_plain(&mid);
    let repo_key = canonical_plain(&repo);
    assert_ne!(ws_key, repo_key);
    for key in [&ws_key, &mid_key, &repo_key] {
        let entry = projects
            .get(key)
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| panic!("missing key {key:?} in {projects:?}"));
        assert_eq!(
            entry.get("trust_level").and_then(toml::Value::as_str),
            Some("untrusted")
        );
    }

    // Verbatim prefix stripping handles both drive paths and UNC shares.
    assert_eq!(
        zeal_agents::codex::strip_windows_verbatim_prefix(r"\\?\UNC\server\share\repo"),
        r"\\server\share\repo"
    );
    assert_eq!(
        zeal_agents::codex::strip_windows_verbatim_prefix(r"\\?\C:\repo"),
        r"C:\repo"
    );

    // Missing workspace cannot be canonicalized -> fails closed.
    let missing = BackendTurnRequest {
        workspace_root: dir.path().join("does-not-exist"),
        ..untrusted.clone()
    };
    assert!(backend.build_args(&missing).is_err());

    // Trusted adds no isolation override.
    let trusted = BackendTurnRequest {
        project_config_trusted: true,
        ..untrusted
    };
    let trusted_args = backend.build_args(&trusted).expect("trusted args");
    assert!(!trusted_args.iter().any(|a| a.contains("untrusted")));
}

#[tokio::test]
async fn codex_ignores_low_usage_rate_limits_fails_on_failed_turn_and_extracts_cached_or_map_paths()
{
    // 1. Low-usage rateLimits telemetry must NOT emit RateLimitHit; failed turn MUST error.
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock_server = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t1\"}}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u1\"}}}\n")
            .await
            .expect("w");
        server_write.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"account/rateLimits/updated\",\"params\":{\"rateLimits\":{\"primary\":{\"usedPercent\":12,\"resetsAt\":1760000000}}}}\n").await.expect("w");
        server_write.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"u1\",\"status\":\"failed\",\"error\":{\"message\":\"context limit exceeded\"}}}}\n").await.expect("w");
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let err = run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect_err("failed turn must return Err");
    mock_server.await.expect("mock");
    assert!(
        err.to_string().contains("context limit exceeded"),
        "unexpected error: {err}"
    );
    while let Some(ev) = ev_rx.recv().await {
        assert!(
            !matches!(ev, BackendEvent::RateLimitHit { .. }),
            "low-usage rateLimits must not emit RateLimitHit: {ev:?}"
        );
    }

    // 2. fileChange approval with omitted changes uses cached item/started paths + grantRoot.
    let (client_io2, server_io2) = tokio::io::duplex(32 * 1024);
    let (server_read2, mut server_write2) = tokio::io::split(server_io2);
    let (client_read2, client_write2) = tokio::io::split(client_io2);

    let mock_server2 = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read2);
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t2\"}}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u2\"}}}\n")
            .await
            .expect("w");
        server_write2.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"item/started\",\"params\":{\"item\":{\"id\":\"fc_9\",\"type\":\"fileChange\",\"changes\":{\"src/secret.rs\":{\"kind\":\"update\"}}}}}\n").await.expect("w");
        server_write2.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":501,\"method\":\"item/fileChange/requestApproval\",\"params\":{\"itemId\":\"fc_9\",\"grantRoot\":\"C:\\\\outside\"}}\n").await.expect("w");
        let _ = read_json_line(&mut reader).await;
        server_write2.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"u2\",\"status\":\"completed\"}}}\n").await.expect("w");
    });

    let captured_q = Arc::new(Mutex::new(None::<BackendPermissionQuery>));
    let cq = Arc::clone(&captured_q);
    let on_perm2: PermissionCallback = Arc::new(move |q| {
        *cq.lock().expect("lock") = Some(q);
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "nope".into(),
            }
        })
    });
    let (ev_tx2, _ev_rx2) = mpsc::channel(16);
    run_jsonrpc_protocol(
        BufReader::new(client_read2),
        client_write2,
        sample_req(None),
        ev_tx2,
        on_perm2,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("completed");
    mock_server2.await.expect("mock2");
    let q = captured_q.lock().expect("lock").clone().expect("query");
    let paths: Vec<&str> = q
        .input
        .get("paths")
        .and_then(Value::as_array)
        .expect("paths array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        paths.contains(&"src/secret.rs"),
        "missing cached object-map path: {paths:?}"
    );
    assert!(
        paths.contains(&"C:\\outside"),
        "missing grantRoot path: {paths:?}"
    );
}

#[tokio::test]
async fn codex_tool_summary_redacts_secret_crossing_truncation_boundary() {
    let secret = format!("sk-ant-{}", "p4".repeat(12));
    let cmd = format!("{} {secret}", "a".repeat(110));
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let cmd_clone = cmd.clone();
    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t1\"}}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u1\"}}}\n")
            .await
            .expect("w");
        let started = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "item/started",
            "params": {
                "item": {
                    "id": "cmd_1",
                    "type": "commandExecution",
                    "command": cmd_clone,
                }
            }
        });
        server_write
            .write_all(format!("{started}\n").as_bytes())
            .await
            .expect("w");
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"u1\",\"status\":\"completed\"}}}\n")
            .await
            .expect("w");
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("completed");
    mock.await.expect("mock");

    let mut found = None;
    while let Ok(ev) = ev_rx.try_recv() {
        if let BackendEvent::ToolCallStarted { input_summary, .. } = ev {
            found = Some(input_summary);
        }
    }
    let summary = found.expect("ToolCallStarted");
    assert!(
        !summary.contains(&secret) && !summary.contains("sk-ant-"),
        "secret leaked in Codex tool summary: {summary}"
    );
}

#[tokio::test]
async fn codex_missing_token_fields_stay_unknown() {
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t1\"}}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u1\"}}}\n")
            .await
            .expect("w");
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"thread/tokenUsage/updated\",\"params\":{\"tokenUsage\":{\"last\":{\"inputTokens\":80},\"modelContextWindow\":null}}}\n")
            .await
            .expect("w");
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"u1\",\"status\":\"completed\"}}}\n")
            .await
            .expect("w");
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        run_jsonrpc_protocol(
            BufReader::new(client_read),
            client_write,
            sample_req(None),
            ev_tx,
            on_perm,
            Duration::from_secs(5),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("protocol timeout")
    .expect("completed");
    tokio::time::timeout(Duration::from_secs(5), mock)
        .await
        .expect("mock timeout")
        .expect("mock");

    let mut usage = None;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .expect("recv timeout")
    {
        if matches!(ev, BackendEvent::UsageUpdated { .. }) {
            usage = Some(ev);
        }
    }
    assert_eq!(
        usage,
        Some(BackendEvent::UsageUpdated {
            input_tokens: Some(80),
            cached_tokens: None,
            output_tokens: None,
            cost_micros: None,
            context_window_tokens: None,
        })
    );
}

#[tokio::test]
async fn codex_injects_bridge_mcp_server_on_thread_start_and_resume() {
    use zeal_agents::BridgeEndpointConfig;

    for (ext_id, expected_method) in [(None, "thread/start"), (Some("thr-prev"), "thread/resume")] {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (client_read, client_write) = tokio::io::split(client_io);

        let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
        let cap_clone = Arc::clone(&captured);

        let mock = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            // initialize
            let _ = read_json_line(&mut reader).await;
            server_write
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
                .await
                .expect("init resp");
            // initialized
            let _ = read_json_line(&mut reader).await;
            // thread/start or thread/resume
            if let Some(msg) = read_json_line(&mut reader).await {
                cap_clone.lock().expect("lock").push(msg);
            }
            server_write
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"thr-1\"}}}\n",
                )
                .await
                .expect("thread resp");
            // turn/start
            let _ = read_json_line(&mut reader).await;
            server_write
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"t1\"}}\n",
                )
                .await
                .expect("done");
            let _ = server_write.shutdown().await;
        });

        let mut req = sample_req(ext_id);
        req.bridge_endpoint = Some(BridgeEndpointConfig {
            url: "http://127.0.0.1:45555/mcp".to_string(),
            bearer_token: "codex-bridge-tok".to_string(),
        });
        let (ev_tx, _ev_rx) = mpsc::channel(16);
        let on_perm: PermissionCallback = Arc::new(|_| {
            Box::pin(async {
                BackendPermissionReply::Deny {
                    message: "unused".into(),
                }
            })
        });
        run_jsonrpc_protocol(
            BufReader::new(client_read),
            client_write,
            req,
            ev_tx,
            on_perm,
            Duration::from_secs(5),
            CancellationToken::new(),
        )
        .await
        .expect("protocol ok");
        mock.await.expect("mock");

        let sent = captured.lock().expect("lock");
        let thread_msg = &sent[0];
        assert_eq!(thread_msg["method"], expected_method);
        assert_eq!(thread_msg["params"]["mcpServers"]["zeal"]["type"], "http");
        assert_eq!(
            thread_msg["params"]["mcpServers"]["zeal"]["url"],
            "http://127.0.0.1:45555/mcp"
        );
        assert_eq!(
            thread_msg["params"]["mcpServers"]["zeal"]["headers"]["Authorization"],
            "Bearer codex-bridge-tok"
        );
    }
}

#[tokio::test]
async fn codex_normalizes_declined_cancelled_failed_and_output() {
    use zeal_protocol::ToolCallStatus;

    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .expect("init");
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t1\"}}}\n")
            .await
            .expect("thread");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u1\"}}}\n")
            .await
            .expect("turn");
        for line in [
            r#"{"jsonrpc":"2.0","method":"item/started","params":{"item":{"id":"c1","type":"commandExecution","command":"rm -rf /tmp/x","cwd":"/repo"}}}"#,
            r#"{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"id":"c1","type":"commandExecution","status":"declined"}}}"#,
            r#"{"jsonrpc":"2.0","method":"item/started","params":{"item":{"id":"c2","type":"commandExecution","command":"sleep 60"}}}"#,
            r#"{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"id":"c2","type":"commandExecution","status":"cancelled"}}}"#,
            r#"{"jsonrpc":"2.0","method":"item/started","params":{"item":{"id":"c3","type":"commandExecution","command":"cargo test"}}}"#,
            r#"{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"id":"c3","type":"commandExecution","status":"completed","exitCode":1,"aggregatedOutput":"test failed\ndetails"}}}"#,
            r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"u1","status":"completed"}}}"#,
        ] {
            server_write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .expect("write");
        }
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(32);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("codex ok");
    mock.await.expect("mock");

    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        events.push(ev);
    }
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error: true,
            status: ToolCallStatus::Denied,
            ..
        } if call_id == "c1"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error: false,
            status: ToolCallStatus::Cancelled,
            ..
        } if call_id == "c2"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error: true,
            status: ToolCallStatus::Failed,
            output: Some(out),
            ..
        } if call_id == "c3" && out == "test failed\ndetails"
    )));
}

#[tokio::test]
async fn codex_parses_turn_plan_updated_notifications() {
    use zeal_protocol::PlanEntryStatus;

    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await; // initialize
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await; // initialized
        let _ = read_json_line(&mut reader).await; // thread/start
        server_write
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"thr_plan\"}}}\n",
            )
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await; // turn/start
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"t1\"}}}\n")
            .await
            .unwrap();
        server_write
            .write_all(
                br#"{"jsonrpc":"2.0","method":"turn/plan/updated","params":{"explanation":"Updated execution plan","plan":[{"step":"Check protocol","status":"completed"},{"step":"Implement parser","status":"inProgress"},{"step":"Verify clippy","status":"pending"}]}}"#,
            )
            .await
            .unwrap();
        server_write.write_all(b"\n").await.unwrap();
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{}}\n")
            .await
            .unwrap();
    });

    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("codex ok");
    mock.await.expect("mock");

    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        events.push(ev);
    }
    let plan = events.iter().find_map(|e| match e {
        BackendEvent::PlanUpdated {
            explanation,
            entries,
        } => Some((explanation.clone(), entries.clone())),
        _ => None,
    });
    let (explanation, entries) = plan.expect("expected PlanUpdated");
    assert_eq!(explanation.as_deref(), Some("Updated execution plan"));
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].content, "Check protocol");
    assert_eq!(entries[0].status, PlanEntryStatus::Completed);
    assert_eq!(entries[1].status, PlanEntryStatus::InProgress);
    assert_eq!(entries[2].status, PlanEntryStatus::Pending);
}

/// Plays `lines` as the server: one reply each for `initialize` and the thread request, then the
/// rest after `turn/start`. Returns the result, the events and everything Zeal sent.
async fn run_codex_script(
    ext_id: Option<&str>,
    lines: &[&str],
) -> (Result<(), AgentError>, Vec<BackendEvent>, Vec<Value>) {
    let script: Vec<String> = lines.iter().map(|s| format!("{s}\n")).collect();
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let mut sent = Vec::new();
        sent.extend(read_json_line(&mut reader).await); // initialize
        server_write.write_all(script[0].as_bytes()).await.unwrap();
        sent.extend(read_json_line(&mut reader).await); // initialized
        sent.extend(read_json_line(&mut reader).await); // thread/start or thread/resume
        server_write.write_all(script[1].as_bytes()).await.unwrap();
        if let Some(turn) = read_json_line(&mut reader).await {
            sent.push(turn);
            server_write
                .write_all(script[2..].concat().as_bytes())
                .await
                .unwrap();
            let _ = server_write.shutdown().await;
            while let Some(msg) = read_json_line(&mut reader).await {
                sent.push(msg);
            }
        }
        sent
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let res = run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(ext_id),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await;
    let sent = mock.await.expect("mock");
    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        events.push(ev);
    }
    (res, events, sent)
}

/// D6: the user's own `approvals_reviewer` must not answer approvals in place of Zeal's broker.
#[tokio::test]
async fn codex_keeps_approvals_with_zeal_or_fails_closed() {
    let refused = read_fixture("codex_other_reviewer_thread.ndjson");
    let refused: Vec<&str> = refused.lines().collect();
    for ext_id in [None, Some("thr_rev")] {
        let (res, events, sent) = run_codex_script(ext_id, &refused).await;
        let thread = &sent[2]["params"];
        assert_eq!(thread["approvalsReviewer"], "user");
        // Codex before 0.115 has no reviewer field and uses this feature instead.
        assert_eq!(thread["config"]["features.guardian_approval"], false);
        let err = res.expect_err("another reviewer is refused").to_string();
        assert!(err.contains("auto_review"), "{err}");
        assert_eq!(sent.len(), 3, "the prompt must not be sent: {sent:?}");
        assert!(events.is_empty(), "{events:?}");
    }

    // Reported as the user at first, but Codex still reviews an action itself.
    let reviewed = read_fixture("codex_auto_review_turn.ndjson");
    let reviewed: Vec<&str> = reviewed.lines().collect();
    let (res, events, sent) = run_codex_script(None, &reviewed).await;
    assert_eq!(sent[3]["method"], "turn/start");
    assert_eq!(sent[3]["params"]["approvalsReviewer"], "user");
    res.expect_err("a Codex review ends the turn");
    assert_eq!(sent[4]["method"], "turn/interrupt");
    assert!(!events.contains(&BackendEvent::TurnCompleted));
}

#[tokio::test]
async fn codex_reports_reroutes_and_never_a_rejected_model() {
    // Handwritten fixtures based on openai/codex JSON-RPC types (not live-recorded).
    async fn run_script(lines: &[&str]) -> (Result<(), AgentError>, Vec<BackendEvent>) {
        let (res, events, _) = run_codex_script(None, lines).await;
        (res, events)
    }

    // 1. Mid-stream reroute on active thread reports both models; other thread reroute is ignored.
    let (res, events) = run_script(&[
        r#"{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex-cli/0.40.0"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"thr_main"},"model":"gpt-5.4"}}"#,
        r#"{"jsonrpc":"2.0","id":3,"result":{"turn":{"id":"turn_1","status":"inProgress"}}}"#,
        r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":"part 1"}}"#,
        r#"{"jsonrpc":"2.0","method":"model/rerouted","params":{"threadId":"thr_other","turnId":"turn_9","fromModel":"gpt-5.4","toModel":"gpt-5.4-other","reason":"ignored"}}"#,
        r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":" part 2"}}"#,
        r#"{"jsonrpc":"2.0","method":"model/rerouted","params":{"threadId":"thr_main","turnId":"turn_1","fromModel":"gpt-5.4","toModel":"gpt-5.4-mini","reason":"capacity"}}"#,
        r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":" part 3"}}"#,
        r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"turn_1","status":"completed"}}}"#,
    ])
    .await;
    res.expect("reroute turn ok");
    let reported: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            BackendEvent::ModelReported(m) => Some(m.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reported, vec!["gpt-5.4", "gpt-5.4-mini"]);

    // 2. Failed turn with no output must NOT report the thread's model.
    let (res, events) = run_script(&[
        r#"{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex-cli/0.40.0"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"thr_fail"},"model":"bad-model"}}"#,
        r#"{"jsonrpc":"2.0","id":3,"result":{"turn":{"id":"turn_1","status":"inProgress"}}}"#,
        r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"turn_1","status":"failed","error":{"message":"model is not supported when using codex"}}}}"#,
    ])
    .await;
    assert!(res.is_err());
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, BackendEvent::ModelReported(_))),
        "failed turn without output must not report a model"
    );

    // 3. Older Codex thread response without `model` reports nothing.
    let (res, events) = run_script(&[
        r#"{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex-cli/0.39.0"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"thr_old"}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"result":{"turn":{"id":"turn_1","status":"inProgress"}}}"#,
        r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":"ok"}}"#,
        r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"turn_1","status":"completed"}}}"#,
    ])
    .await;
    res.expect("old codex ok");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, BackendEvent::ModelReported(_))),
        "missing model field must report nothing"
    );
}

#[tokio::test]
async fn codex_emits_only_summary_reasoning_and_streams_delta_before_completion() {
    use tokio::sync::oneshot;

    // 1. With summaryTextDelta + hidden textDelta: emit summary ONLY, never hidden textDelta.
    //    Also pause server before turn/completed and prove TokenDelta arrived first.
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let (allow_finish_tx, allow_finish_rx) = oneshot::channel::<()>();

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t1\"}}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u1\"}}}\n")
            .await
            .unwrap();
        for line in [
            r#"{"jsonrpc":"2.0","method":"item/reasoning/textDelta","params":{"delta":"HIDDEN_CHAIN_OF_THOUGHT"}}"#,
            r#"{"jsonrpc":"2.0","method":"item/reasoning/summaryTextDelta","params":{"delta":"Visible summary"}}"#,
            r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":"First chunk"}}"#,
        ] {
            server_write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
        }
        server_write.flush().await.unwrap();
        let _ = allow_finish_rx.await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"u1\",\"status\":\"completed\"}}}\n")
            .await
            .unwrap();
    });

    let (ev_tx, mut ev_rx) = mpsc::channel(32);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let proto = tokio::spawn(run_jsonrpc_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    ));

    let mut seen_before_finish = Vec::new();
    let saw_delta = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = ev_rx.recv().await {
            let is_first_chunk = ev == BackendEvent::TokenDelta("First chunk".to_string());
            seen_before_finish.push(ev);
            if is_first_chunk {
                return true;
            }
        }
        false
    })
    .await
    .expect("timeout waiting for progressive delta");
    assert!(saw_delta, "TokenDelta must arrive before turn/completed");
    assert!(
        seen_before_finish.contains(&BackendEvent::ThinkingDelta("Visible summary".to_string())),
        "expected summaryTextDelta: {seen_before_finish:?}"
    );
    assert!(
        !seen_before_finish.iter().any(|e| matches!(
            e,
            BackendEvent::ThinkingDelta(text) if text.contains("HIDDEN_CHAIN_OF_THOUGHT")
        )),
        "hidden item/reasoning/textDelta must never be emitted: {seen_before_finish:?}"
    );

    let _ = allow_finish_tx.send(());
    proto.await.expect("proto join").expect("proto ok");
    mock.await.expect("mock join");

    // 2. Without any reasoning summary, direct TokenDelta still streams cleanly.
    let (client_io2, server_io2) = tokio::io::duplex(32 * 1024);
    let (server_read2, mut server_write2) = tokio::io::split(server_io2);
    let (client_read2, client_write2) = tokio::io::split(client_io2);
    let mock2 = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read2);
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t2\"}}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u2\"}}}\n")
            .await
            .unwrap();
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"item/agentMessage/delta\",\"params\":{\"delta\":\"direct\"}}\n")
            .await
            .unwrap();
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"u2\",\"status\":\"completed\"}}}\n")
            .await
            .unwrap();
    });
    let (ev_tx2, mut ev_rx2) = mpsc::channel(16);
    let on_perm2: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    run_jsonrpc_protocol(
        BufReader::new(client_read2),
        client_write2,
        sample_req(None),
        ev_tx2,
        on_perm2,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("direct delta turn ok");
    mock2.await.expect("mock2");
    let mut events2 = Vec::new();
    while let Some(ev) = ev_rx2.recv().await {
        events2.push(ev);
    }
    assert!(events2.contains(&BackendEvent::TokenDelta("direct".to_string())));
    assert!(
        !events2
            .iter()
            .any(|e| matches!(e, BackendEvent::ThinkingDelta(_)))
    );
}

#[tokio::test(start_paused = true)]
async fn codex_bounds_startup_stages_without_timing_out_active_stream_or_permission() {
    use zeal_agents::codex::run_jsonrpc_protocol_with_timeouts;

    let startup_timeout = Duration::from_millis(120);

    // 1. Silent during initialize / thread/start / turn/start all time out with stage label.
    for (respond_up_to, expected_stage) in [
        (0usize, "initialize"),
        (1usize, "thread/start"),
        (2usize, "turn/start"),
    ] {
        let (client_io, server_io) = tokio::io::duplex(32 * 1024);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (client_read, client_write) = tokio::io::split(client_io);

        let mock = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let _ = read_json_line(&mut reader).await; // initialize
            if respond_up_to >= 1 {
                server_write
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
                    .await
                    .unwrap();
                let _ = read_json_line(&mut reader).await; // initialized
                let _ = read_json_line(&mut reader).await; // thread/start
            }
            if respond_up_to >= 2 {
                server_write
                    .write_all(
                        b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t1\"}}}\n",
                    )
                    .await
                    .unwrap();
                let _ = read_json_line(&mut reader).await; // turn/start
            }
            // Stay silent beyond startup_timeout.
            tokio::time::sleep(Duration::from_secs(60)).await;
        });

        let (ev_tx, _ev_rx) = mpsc::channel(16);
        let on_perm: PermissionCallback = Arc::new(|_| {
            Box::pin(async {
                BackendPermissionReply::Deny {
                    message: "unused".into(),
                }
            })
        });
        let err = run_jsonrpc_protocol_with_timeouts(
            BufReader::new(client_read),
            client_write,
            sample_req(None),
            ev_tx,
            on_perm,
            zeal_agents::codex::DEFAULT_PERMISSION_TIMEOUT,
            startup_timeout,
            CancellationToken::new(),
        )
        .await
        .expect_err("expected startup timeout");
        mock.abort();
        let msg = err.to_string();
        assert!(
            msg.contains("timed out during startup") && msg.contains(expected_stage),
            "expected timeout naming {expected_stage}, got: {msg}"
        );
    }

    // 2. Active stream pause and permission wait far beyond startup_timeout MUST succeed.
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t1\"}}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u1\"}}}\n")
            .await
            .unwrap();
        // Long active work pause (60s >> 120ms startup_timeout).
        tokio::time::sleep(Duration::from_secs(60)).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"item/commandExecution/requestApproval\",\"params\":{\"command\":\"cargo check\"}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"item/agentMessage/delta\",\"params\":{\"delta\":\"done\"}}\n")
            .await
            .unwrap();
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"u1\",\"status\":\"completed\"}}}\n")
            .await
            .unwrap();
    });
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });
    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    run_jsonrpc_protocol_with_timeouts(
        BufReader::new(client_read),
        client_write,
        sample_req(None),
        ev_tx,
        on_perm,
        zeal_agents::codex::DEFAULT_PERMISSION_TIMEOUT,
        startup_timeout,
        CancellationToken::new(),
    )
    .await
    .expect("active stream and permission wait must not hit startup timeout");
    mock.await.expect("mock");
    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        events.push(ev);
    }
    assert!(events.contains(&BackendEvent::TokenDelta("done".to_string())));

    // 3. Startup RPC error names the stage and redacts secrets.
    let (client_io3, server_io3) = tokio::io::duplex(32 * 1024);
    let (server_read3, mut server_write3) = tokio::io::split(server_io3);
    let (client_read3, client_write3) = tokio::io::split(client_io3);
    let secret = format!("sk-ant-api03-{}", "x9".repeat(12));
    let secret_clone = secret.clone();
    let mock3 = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read3);
        let _ = read_json_line(&mut reader).await;
        let err_line = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": { "code": -32000, "message": format!("auth failed using {secret_clone}") }
        });
        server_write3
            .write_all(format!("{err_line}\n").as_bytes())
            .await
            .unwrap();
    });
    let (ev_tx3, _ev_rx3) = mpsc::channel(16);
    let on_perm3: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let err3 = run_jsonrpc_protocol_with_timeouts(
        BufReader::new(client_read3),
        client_write3,
        sample_req(None),
        ev_tx3,
        on_perm3,
        Duration::from_secs(5),
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect_err("expected RPC error");
    mock3.await.expect("mock3");
    let msg3 = err3.to_string();
    assert!(msg3.contains("initialize error"), "got: {msg3}");
    assert!(!msg3.contains(&secret), "secret leaked: {msg3}");
}

#[tokio::test]
async fn codex_cancels_promptly_on_blocked_write_and_silent_child() {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::AsyncWrite;
    use zeal_agents::AgentBackend;
    use zeal_agents::codex::run_jsonrpc_protocol_with_timeouts;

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

    // 1. Blocked write during initialize cancels promptly.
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
    let start = tokio::time::Instant::now();
    let err = run_jsonrpc_protocol_with_timeouts(
        BufReader::new(server_io),
        PendingWriter(Some(cancel.clone())),
        sample_req(None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        Duration::from_secs(5),
        cancel,
    )
    .await
    .expect_err("expected cancelled");
    assert!(matches!(err, AgentError::Cancelled), "got {err:?}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "blocked write cancel took {:?}",
        start.elapsed()
    );

    // 2. Blocked write during startup without cancel times out instead of hanging.
    let (_client_io2, server_io2) = tokio::io::duplex(1024);
    let (ev_tx2, _ev_rx2) = mpsc::channel(8);
    let on_perm2: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let err2 = run_jsonrpc_protocol_with_timeouts(
        BufReader::new(server_io2),
        PendingWriter(None),
        sample_req(None),
        ev_tx2,
        on_perm2,
        Duration::from_secs(5),
        Duration::from_millis(80),
        CancellationToken::new(),
    )
    .await
    .expect_err("expected write timeout");
    assert!(
        err2.to_string().contains("timed out writing initialize"),
        "got {err2}"
    );

    // 2b. Cancel during Streaming while turn/interrupt write blocks finishes within ~250ms bound.
    struct SwitchablePendingWriter {
        block: Arc<std::sync::atomic::AtomicBool>,
        inner: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    }
    impl AsyncWrite for SwitchablePendingWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if self.block.load(std::sync::atomic::Ordering::SeqCst) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.block.load(std::sync::atomic::Ordering::SeqCst) {
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll_flush(cx)
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    let (client_io_int, server_io_int) = tokio::io::duplex(32 * 1024);
    let (server_read_int, mut server_write_int) = tokio::io::split(server_io_int);
    let (client_read_int, client_write_int) = tokio::io::split(client_io_int);
    let (streaming_tx, streaming_rx) = tokio::sync::oneshot::channel::<()>();
    let block_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let block_flag_trig = Arc::clone(&block_flag);
    let mock_int = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read_int);
        let _ = read_json_line(&mut reader).await;
        server_write_int
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        let _ = read_json_line(&mut reader).await;
        server_write_int
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"thread\":{\"id\":\"t-int\"}}}\n",
            )
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        server_write_int
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"turn\":{\"id\":\"u-int\"}}}\n")
            .await
            .unwrap();
        server_write_int
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"item/agentMessage/delta\",\"params\":{\"delta\":\"partial\"}}\n")
            .await
            .unwrap();
        let _ = streaming_tx.send(());
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    let cancel_int = CancellationToken::new();
    let cancel_int_trig = cancel_int.clone();
    tokio::spawn(async move {
        let _ = streaming_rx.await;
        block_flag_trig.store(true, std::sync::atomic::Ordering::SeqCst);
        cancel_int_trig.cancel();
    });
    let (ev_tx_int, _ev_rx_int) = mpsc::channel(16);
    let on_perm_int: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t_int = tokio::time::Instant::now();
    let err_int = run_jsonrpc_protocol_with_timeouts(
        BufReader::new(client_read_int),
        SwitchablePendingWriter {
            block: block_flag,
            inner: client_write_int,
        },
        sample_req(None),
        ev_tx_int,
        on_perm_int,
        Duration::from_secs(5),
        Duration::from_secs(5),
        cancel_int,
    )
    .await
    .expect_err("blocked interrupt must cancel promptly");
    let int_elapsed = t_int.elapsed();
    mock_int.abort();
    assert!(matches!(err_int, AgentError::Cancelled), "got {err_int:?}");
    assert!(
        int_elapsed < Duration::from_secs(2),
        "blocked turn/interrupt cancel took {int_elapsed:?}"
    );

    // 3. Controlled silent child process: startup timeout AND cancel both recover promptly.
    let dir = tempfile::TempDir::new().expect("tempdir");
    #[cfg(windows)]
    let script_path = {
        let p = dir.path().join("silent_codex.cmd");
        std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").expect("write script");
        p
    };
    #[cfg(not(windows))]
    let script_path = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("silent_codex.sh");
        std::fs::write(&p, "#!/bin/sh\nsleep 30\n").expect("write script");
        let mut perms = std::fs::metadata(&p).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).expect("chmod");
        p
    };

    let backend_timeout = CodexBackend::new(CodexConfig {
        binary: script_path.clone(),
        startup_timeout: Duration::from_millis(150),
        ..CodexConfig::default()
    });
    let mut req = sample_req(None);
    req.workspace_root = dir.path().to_path_buf();
    let (ev_tx3, _ev_rx3) = mpsc::channel(8);
    let on_perm3: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t0 = tokio::time::Instant::now();
    let err3 = backend_timeout
        .run_turn(
            req.clone(),
            ev_tx3,
            on_perm3,
            None,
            CancellationToken::new(),
        )
        .await
        .expect_err("silent child must time out during startup");
    let timeout_elapsed = t0.elapsed();
    assert!(
        err3.to_string().contains("timed out during startup")
            && err3.to_string().contains("initialize"),
        "unexpected error: {err3}"
    );
    assert!(
        timeout_elapsed < Duration::from_secs(5),
        "silent child startup timeout cleanup took {timeout_elapsed:?}"
    );

    let backend_cancel = CodexBackend::new(CodexConfig {
        binary: script_path,
        startup_timeout: Duration::from_secs(30),
        ..CodexConfig::default()
    });
    let cancel_child = CancellationToken::new();
    let cancel_trigger = cancel_child.clone();
    let spawned = Arc::new(tokio::sync::Notify::new());
    let spawned_cb = Arc::clone(&spawned);
    let on_spawn: zeal_agents::ChildPidCallback = Arc::new(move |_pid| {
        spawned_cb.notify_one();
    });
    tokio::spawn(async move {
        spawned.notified().await;
        cancel_trigger.cancel();
    });
    let (ev_tx4, _ev_rx4) = mpsc::channel(8);
    let on_perm4: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t1 = tokio::time::Instant::now();
    let err4 = backend_cancel
        .run_turn(req, ev_tx4, on_perm4, Some(on_spawn), cancel_child)
        .await
        .expect_err("silent child must cancel promptly");
    let cancel_elapsed = t1.elapsed();
    assert!(matches!(err4, AgentError::Cancelled), "got {err4:?}");
    assert!(
        cancel_elapsed < Duration::from_secs(5),
        "silent child cancel cleanup took {cancel_elapsed:?}"
    );
}
