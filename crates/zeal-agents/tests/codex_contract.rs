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
        after_tool: None,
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
    assert!(events.contains(&BackendEvent::ThinkingDelta(
        "Inspecting repo layout".into()
    )));
    assert!(events.iter().any(|e| matches!(e, BackendEvent::ToolCallStarted { call_id, tool_name, .. } if call_id == "cmd_1" && tool_name == "Bash")));
    assert!(events.iter().any(|e| matches!(e, BackendEvent::ToolCallOutput { call_id, chunk, .. } if call_id == "cmd_1" && chunk.contains("running 4 tests"))));
    assert!(events.iter().any(|e| matches!(e, BackendEvent::ToolCallCompleted { call_id, is_error: false, .. } if call_id == "cmd_1")));
    assert!(events.contains(&BackendEvent::TokenDelta("All tests ".into())));
    assert!(events.contains(&BackendEvent::TokenDelta("passed.".into())));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::UsageUpdated {
            input_tokens: Some(200),
            cached_tokens: Some(50),
            output_tokens: Some(40),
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
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"turn/completed\",\"params\":{}}\n")
            .await
            .expect("completed");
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
        sample_req(Some("thr_123")),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("resume ok");
    mock_server.await.expect("mock");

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
}

#[tokio::test]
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
        Duration::from_secs(5),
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
    let args = backend.build_args();
    assert_eq!(args.first().map(String::as_str), Some("app-server"));
    assert!(!args.iter().any(|a| a.contains("dangerously-bypass")));
    assert!(!args.iter().any(|a| a == "never"));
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
