use serde_json::{Value, json};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::acp::run_acp_protocol;
use zeal_agents::acp_server::{AcpServerHandler, AcpServerUpdate, run_acp_server};
use zeal_agents::{
    AcpAgentConfig, AcpBackend, AgentBackend, AgentError, BackendEvent, BackendPermissionQuery,
    BackendPermissionReply, BackendTurnRequest, PermissionCallback, builtin_acp_presets,
};
use zeal_protocol::BackendKind;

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

fn sample_req(ws: PathBuf, ext_id: Option<&str>) -> BackendTurnRequest {
    BackendTurnRequest {
        session_id: "sess-acp".to_string(),
        workspace_root: ws,
        prompt: "run checks".to_string(),
        external_session_id: ext_id.map(str::to_string),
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
    }
}

/// A request for the tests that go on to resolve and start the program.
fn trusted_req(ws: PathBuf) -> BackendTurnRequest {
    BackendTurnRequest {
        project_config_trusted: true,
        ..sample_req(ws, None)
    }
}

#[tokio::test]
async fn acp_client_streams_recorded_turn_and_ignores_unknown_updates() {
    let fixture = read_fixture("acp_streaming_turn.ndjson");
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sent_clone = Arc::clone(&sent);

    let mock_server = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let lines: Vec<&str> = fixture.lines().collect();

        if let Some(m) = read_json_line(&mut reader).await {
            sent_clone.lock().expect("lock").push(m);
        }
        server_write
            .write_all(format!("{}\n", lines[0]).as_bytes())
            .await
            .expect("init resp");

        if let Some(m) = read_json_line(&mut reader).await {
            sent_clone.lock().expect("lock").push(m);
        }
        server_write
            .write_all(format!("{}\n", lines[1]).as_bytes())
            .await
            .expect("new resp");

        if let Some(m) = read_json_line(&mut reader).await {
            sent_clone.lock().expect("lock").push(m);
        }
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{}}\n")
            .await
            .unwrap();
        let prompt = read_json_line(&mut reader).await.unwrap();
        sent_clone.lock().expect("lock").push(prompt);
        for line in &lines[2..] {
            server_write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .expect("stream line");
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

    run_acp_protocol(
        BufReader::new(client_read),
        client_write,
        BackendTurnRequest {
            model: Some("gemini-test".into()),
            ..sample_req(PathBuf::from("C:\\repo"), None)
        },
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("acp stream ok");
    mock_server.await.expect("mock");

    let sent_msgs = sent.lock().expect("lock").clone();
    assert_eq!(
        sent_msgs[0].get("method").and_then(Value::as_str),
        Some("initialize")
    );
    assert_eq!(
        sent_msgs[1].get("method").and_then(Value::as_str),
        Some("session/new")
    );
    assert_eq!(sent_msgs[2]["method"], "session/set_model");
    assert_eq!(sent_msgs[2]["params"]["modelId"], "gemini-test");
    assert_eq!(
        sent_msgs[3].get("method").and_then(Value::as_str),
        Some("session/prompt")
    );

    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        events.push(ev);
    }
    assert!(events.contains(&BackendEvent::ExternalSessionId("acp-1".into())));
    assert!(events.contains(&BackendEvent::ThinkingDelta("Planning edit".into())));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallStarted { call_id, tool_name, .. }
            if call_id == "tc-1" && tool_name == "Bash"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallCompleted { call_id, is_error: false, .. }
            if call_id == "tc-1"
    )));
    assert!(events.contains(&BackendEvent::TokenDelta("All ".into())));
    assert!(events.contains(&BackendEvent::TokenDelta("green.".into())));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::UsageUpdated {
            input_tokens: Some(80),
            output_tokens: Some(6),
            cached_tokens: Some(50),
            ..
        }
    )));
    assert_eq!(events.last(), Some(&BackendEvent::TurnCompleted));
}

#[tokio::test(start_paused = true)]
async fn acp_client_routes_request_permission_allow_and_deny_and_fails_closed_on_timeout_or_cancel()
{
    // 1. Allow + Deny routing against recorded fixture.
    let fixture = read_fixture("acp_permission_turn.ndjson");
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let replies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let replies_clone = Arc::clone(&replies);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let lines: Vec<&str> = fixture.lines().collect();
        let _ = read_json_line(&mut reader).await; // initialize
        server_write
            .write_all(format!("{}\n", lines[0]).as_bytes())
            .await
            .expect("w0");
        let _ = read_json_line(&mut reader).await; // session/new
        server_write
            .write_all(format!("{}\n", lines[1]).as_bytes())
            .await
            .expect("w1");
        let _ = read_json_line(&mut reader).await; // session/prompt
        server_write
            .write_all(format!("{}\n", lines[2]).as_bytes())
            .await
            .expect("w2");
        if let Some(r) = read_json_line(&mut reader).await {
            replies_clone.lock().expect("lock").push(r);
        }
        server_write
            .write_all(format!("{}\n", lines[3]).as_bytes())
            .await
            .expect("w3");
        if let Some(r) = read_json_line(&mut reader).await {
            replies_clone.lock().expect("lock").push(r);
        }
        for line in &lines[4..] {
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
                    message: "blocked secret".into(),
                }
            }
        })
    });
    let (ev_tx, _ev_rx) = mpsc::channel(32);
    run_acp_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx,
        on_perm,
        zeal_agents::acp::DEFAULT_ACP_PERMISSION_TIMEOUT,
        CancellationToken::new(),
    )
    .await
    .expect("permission turn ok");
    mock.await.expect("mock");

    let qs = queries.lock().expect("lock").clone();
    assert_eq!(qs.len(), 2);
    assert_eq!(qs[0].tool_name, "Bash");
    assert_eq!(qs[1].tool_name, "Edit");
    assert_eq!(qs[1].input.get("paths"), Some(&json!([".env"])));

    let rs = replies.lock().expect("lock").clone();
    assert_eq!(rs.len(), 2);
    assert_eq!(
        rs[0]
            .pointer("/result/outcome/outcome")
            .and_then(Value::as_str),
        Some("selected")
    );
    assert_eq!(
        rs[0]
            .pointer("/result/outcome/optionId")
            .and_then(Value::as_str),
        Some("opt-allow")
    );
    assert_eq!(
        rs[1]
            .pointer("/result/outcome/outcome")
            .and_then(Value::as_str),
        Some("selected")
    );
    assert_eq!(
        rs[1]
            .pointer("/result/outcome/optionId")
            .and_then(Value::as_str),
        Some("opt-reject-2")
    );

    // 2. Timeout fails closed with cancelled outcome.
    let (c_io, s_io) = tokio::io::duplex(32 * 1024);
    let (s_read, mut s_write) = tokio::io::split(s_io);
    let (c_read, c_write) = tokio::io::split(c_io);
    let t_reply = Arc::new(Mutex::new(None::<Value>));
    let tr = Arc::clone(&t_reply);
    let server_t = tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let _ = read_json_line(&mut reader).await;
        s_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        s_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"s-t\"}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        s_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"session/request_permission\",\"params\":{\"toolCall\":{\"kind\":\"execute\",\"rawInput\":{\"command\":\"rm -rf /\"}},\"options\":[{\"optionId\":\"allow\",\"kind\":\"allow_once\"}]}}\n")
            .await
            .expect("w");
        *tr.lock().expect("lock") = read_json_line(&mut reader).await;
    });
    let slow_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });
    let (ev_tx2, _ev_rx2) = mpsc::channel(16);
    let err = run_acp_protocol(
        BufReader::new(c_read),
        c_write,
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx2,
        slow_perm,
        Duration::from_millis(80),
        CancellationToken::new(),
    )
    .await
    .expect_err("expected timeout");
    server_t.await.expect("server_t");
    assert!(matches!(err, AgentError::PermissionTimeout), "got {err:?}");
    let reply = t_reply.lock().expect("lock").clone().expect("reply");
    assert_eq!(
        reply
            .pointer("/result/outcome/outcome")
            .and_then(Value::as_str),
        Some("cancelled")
    );

    // 3. Cancel fails closed with cancelled outcome and sends session/cancel notification.
    let (c_io2, s_io2) = tokio::io::duplex(32 * 1024);
    let (s_read2, mut s_write2) = tokio::io::split(s_io2);
    let (c_read2, c_write2) = tokio::io::split(c_io2);
    let c_msgs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let cm = Arc::clone(&c_msgs);
    let server_c = tokio::spawn(async move {
        let mut reader = BufReader::new(s_read2);
        let _ = read_json_line(&mut reader).await;
        s_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        s_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"s-c\"}}\n")
            .await
            .expect("w");
        let _ = read_json_line(&mut reader).await;
        s_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":88,\"method\":\"session/request_permission\",\"params\":{\"toolCall\":{\"kind\":\"execute\",\"rawInput\":{\"command\":\"sleep 10\"}},\"options\":[{\"optionId\":\"allow\",\"kind\":\"allow_once\"}]}}\n")
            .await
            .expect("w");
        while let Some(msg) = read_json_line(&mut reader).await {
            cm.lock().expect("lock").push(msg);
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
    let (ev_tx3, _ev_rx3) = mpsc::channel(16);
    let err2 = run_acp_protocol(
        BufReader::new(c_read2),
        c_write2,
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx3,
        slow_perm2,
        Duration::from_secs(5),
        cancel,
    )
    .await
    .expect_err("expected cancelled");
    server_c.await.expect("server_c");
    assert!(matches!(err2, AgentError::Cancelled), "got {err2:?}");
    let msgs = c_msgs.lock().expect("lock");
    assert!(msgs.iter().any(|m| {
        m.get("id").and_then(Value::as_i64) == Some(88)
            && m.pointer("/result/outcome/outcome").and_then(Value::as_str) == Some("cancelled")
    }));
    assert!(
        msgs.iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("session/cancel"))
    );
}

#[tokio::test]
async fn acp_client_never_inherits_zeal_env_and_has_agy_gemini_opencode_presets() {
    let presets = builtin_acp_presets();
    let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&"agy"), "missing agy preset: {names:?}");
    assert!(
        names.contains(&"gemini"),
        "missing gemini preset: {names:?}"
    );
    assert!(
        names.contains(&"opencode"),
        "missing opencode preset: {names:?}"
    );

    let agy = presets.iter().find(|p| p.name == "agy").expect("agy");
    assert_eq!(agy.args, vec!["acp".to_string()]);
    let gemini = presets.iter().find(|p| p.name == "gemini").expect("gemini");
    assert_eq!(gemini.args, vec!["--experimental-acp".to_string()]);
    let opencode = presets
        .iter()
        .find(|p| p.name == "opencode")
        .expect("opencode");
    assert_eq!(opencode.args, vec!["acp".to_string()]);

    // Workspace-local binary must be refused even when passed as an explicit absolute path.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let planted = dir
        .path()
        .join(if cfg!(windows) { "evil.cmd" } else { "evil.sh" });
    std::fs::write(&planted, b"echo hijacked").expect("write planted");
    let backend = AcpBackend::new(AcpAgentConfig {
        name: "evil".to_string(),
        command: planted,
        args: Vec::new(),
        env: vec![("ZEAL_CONTROL_TOKEN".to_string(), "leak".to_string())],
        permission_timeout: Duration::from_secs(1),
    });
    assert_eq!(backend.kind(), BackendKind::Acp);
    let (ev_tx, _ev_rx) = mpsc::channel(8);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let err = backend
        .run_turn(
            sample_req(dir.path().to_path_buf(), None),
            ev_tx,
            on_perm,
            None,
            CancellationToken::new(),
        )
        .await
        .expect_err("workspace-local ACP binary must be rejected");
    assert!(
        matches!(err, AgentError::SpawnFailed(_)),
        "expected SpawnFailed, got {err:?}"
    );
}

struct MockServerHandler {
    cancelled: Arc<Mutex<Vec<String>>>,
}

impl AcpServerHandler for MockServerHandler {
    fn new_session<'a>(
        &'a self,
        _cwd: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, AgentError>> + Send + 'a>> {
        Box::pin(async { Ok("srv-sess-1".to_string()) })
    }

    fn prompt<'a>(
        &'a self,
        session_id: String,
        prompt: String,
        update_tx: mpsc::Sender<AcpServerUpdate>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, AgentError>> + Send + 'a>> {
        Box::pin(async move {
            if prompt == "hang" {
                cancel.cancelled().await;
                return Ok("cancelled".to_string());
            }
            let _ = update_tx
                .send(AcpServerUpdate::AgentMessageChunk(format!(
                    "echo:{session_id}:{prompt}"
                )))
                .await;
            Ok("end_turn".to_string())
        })
    }

    fn cancel<'a>(
        &'a self,
        session_id: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let cancelled = Arc::clone(&self.cancelled);
        Box::pin(async move {
            cancelled.lock().expect("lock").push(session_id);
            Ok(())
        })
    }
}

#[tokio::test]
async fn acp_server_roundtrip_initialize_new_prompt_and_cancel() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);

    let cancelled = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(MockServerHandler {
        cancelled: Arc::clone(&cancelled),
    });

    let server_task = tokio::spawn(run_acp_server(
        BufReader::new(server_read),
        server_write,
        handler,
    ));

    let mut reader = BufReader::new(client_read);

    // initialize
    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n")
        .await
        .expect("send init");
    let init_resp = read_json_line(&mut reader).await.expect("init resp");
    assert_eq!(init_resp.get("id").and_then(Value::as_i64), Some(1));
    assert_eq!(
        init_resp
            .pointer("/result/protocolVersion")
            .and_then(Value::as_i64),
        Some(1)
    );

    // session/new
    client_write
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/new\",\"params\":{\"cwd\":\".\"}}\n",
        )
        .await
        .expect("send new");
    let new_resp = read_json_line(&mut reader).await.expect("new resp");
    assert_eq!(
        new_resp
            .pointer("/result/sessionId")
            .and_then(Value::as_str),
        Some("srv-sess-1")
    );

    // session/prompt (normal turn)
    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"srv-sess-1\",\"prompt\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n")
        .await
        .expect("send prompt");
    let update = tokio::time::timeout(Duration::from_secs(2), read_json_line(&mut reader))
        .await
        .expect("update timeout")
        .expect("update");
    assert_eq!(
        update.get("method").and_then(Value::as_str),
        Some("session/update")
    );
    assert_eq!(
        update
            .pointer("/params/update/content/text")
            .and_then(Value::as_str),
        Some("echo:srv-sess-1:hi")
    );
    let prompt_resp = tokio::time::timeout(Duration::from_secs(2), read_json_line(&mut reader))
        .await
        .expect("prompt resp timeout")
        .expect("prompt resp");
    assert_eq!(prompt_resp.get("id").and_then(Value::as_i64), Some(3));
    assert_eq!(
        prompt_resp
            .pointer("/result/stopReason")
            .and_then(Value::as_str),
        Some("end_turn")
    );

    // session/prompt (hang) + session/cancel
    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"srv-sess-1\",\"prompt\":[{\"type\":\"text\",\"text\":\"hang\"}]}}\n")
        .await
        .expect("send hang");
    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"srv-sess-1\"}}\n")
        .await
        .expect("send cancel");
    let cancel_resp = tokio::time::timeout(Duration::from_secs(2), read_json_line(&mut reader))
        .await
        .expect("cancel resp timeout")
        .expect("cancel resp");
    assert_eq!(cancel_resp.get("id").and_then(Value::as_i64), Some(4));
    assert_eq!(
        cancel_resp
            .pointer("/result/stopReason")
            .and_then(Value::as_str),
        Some("cancelled")
    );

    client_write.shutdown().await.expect("shutdown");
    drop(client_write);
    tokio::time::timeout(Duration::from_secs(2), server_task)
        .await
        .expect("server shutdown timeout")
        .expect("join")
        .expect("server clean eof");
    assert!(
        cancelled
            .lock()
            .expect("lock")
            .contains(&"srv-sess-1".to_string())
    );
}

#[tokio::test]
async fn acp_permission_merges_raw_input_paths_with_locations_without_dropping_secrets() {
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\n")
            .await
            .expect("init");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"s-merge\"}}\n")
            .await
            .expect("new");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(
                br#"{"jsonrpc":"2.0","id":700,"method":"session/request_permission","params":{"sessionId":"s-merge","toolCall":{"toolCallId":"tc-m","kind":"edit","rawInput":{"paths":[".env"]},"locations":[{"path":"src/lib.rs"}]},"options":[{"optionId":"deny","kind":"reject_once"}]}}"#,
            )
            .await
            .expect("perm");
        server_write.write_all(b"\n").await.expect("nl");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"stopReason\":\"end_turn\"}}\n")
            .await
            .expect("done");
    });

    let captured = Arc::new(Mutex::new(Vec::<BackendPermissionQuery>::new()));
    let cap_clone = Arc::clone(&captured);
    let on_perm: PermissionCallback = Arc::new(move |q| {
        cap_clone.lock().expect("lock").push(q);
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "nope".into(),
            }
        })
    });

    let (ev_tx, _ev_rx) = mpsc::channel(16);
    run_acp_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("protocol ok");
    mock.await.expect("mock");

    let qs = captured.lock().expect("lock").clone();
    assert_eq!(qs.len(), 1);
    let paths: Vec<&str> = qs[0]
        .input
        .get("paths")
        .and_then(Value::as_array)
        .expect("paths array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        paths.contains(&".env"),
        "rawInput.paths must not be overwritten by locations: {paths:?}"
    );
    assert!(
        paths.contains(&"src/lib.rs"),
        "locations path must be merged: {paths:?}"
    );
}

#[tokio::test]
async fn acp_rejects_relative_workspace_binary_and_uncanonicalizable_path() {
    let ws = tempfile::TempDir::new().expect("ws");
    let rel_name = if cfg!(windows) {
        r".\evil.cmd"
    } else {
        "./evil.sh"
    };
    let planted = ws
        .path()
        .join(if cfg!(windows) { "evil.cmd" } else { "evil.sh" });
    std::fs::write(&planted, b"@echo off\r\nexit /b 0\r\n").expect("write planted");

    let backend_rel = AcpBackend::new(AcpAgentConfig {
        name: "rel-evil".to_string(),
        command: PathBuf::from(rel_name),
        args: Vec::new(),
        env: Vec::new(),
        permission_timeout: Duration::from_secs(1),
    });
    let (ev_tx, _ev_rx) = mpsc::channel(4);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let err = backend_rel
        .run_turn(
            trusted_req(ws.path().to_path_buf()),
            ev_tx,
            Arc::clone(&on_perm),
            None,
            CancellationToken::new(),
        )
        .await
        .expect_err("relative workspace binary must be rejected");
    assert!(matches!(err, AgentError::SpawnFailed(_)), "got {err:?}");

    let backend_missing = AcpBackend::new(AcpAgentConfig {
        name: "missing".to_string(),
        command: ws.path().join("does-not-exist-bin"),
        args: Vec::new(),
        env: Vec::new(),
        permission_timeout: Duration::from_secs(1),
    });
    let (ev_tx2, _ev_rx2) = mpsc::channel(4);
    let err2 = backend_missing
        .run_turn(
            trusted_req(ws.path().to_path_buf()),
            ev_tx2,
            on_perm,
            None,
            CancellationToken::new(),
        )
        .await
        .expect_err("missing binary must fail closed");
    assert!(matches!(err2, AgentError::SpawnFailed(_)), "got {err2:?}");
}

#[cfg(windows)]
#[test]
fn acp_env_guard_blocks_overriding_no_default_current_directory_in_exe_path() {
    let vars = vec![
        (
            "NoDefaultCurrentDirectoryInExePath".to_string(),
            "0".to_string(),
        ),
        (
            "nodefaultcurrentdirectoryinexepath".to_string(),
            "0".to_string(),
        ),
        ("FOO".to_string(), "bar".to_string()),
        ("ZEAL_TOKEN".to_string(), "secret".to_string()),
    ];
    let filtered = zeal_agents::acp::filter_acp_env(vars);
    assert_eq!(filtered, vec![("FOO".to_string(), "bar".to_string())]);
}

#[tokio::test]
async fn acp_agent_is_not_started_while_project_config_is_untrusted() {
    let ws = tempfile::TempDir::new().expect("ws");
    let outside = tempfile::TempDir::new().expect("outside");
    let marker = outside.path().join("started");
    let program = outside.path().join(if cfg!(windows) {
        "agent.cmd"
    } else {
        "agent.sh"
    });
    let script = if cfg!(windows) {
        format!("@echo off\r\necho x > \"{}\"\r\n", marker.display())
    } else {
        format!("#!/bin/sh\necho x > '{}'\n", marker.display())
    };
    std::fs::write(&program, script).expect("write agent");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let backend = AcpBackend::new(AcpAgentConfig {
        name: "agent".to_string(),
        command: program,
        args: Vec::new(),
        env: Vec::new(),
        permission_timeout: Duration::from_secs(1),
    });
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });

    for trusted in [false, true] {
        let mut req = sample_req(ws.path().to_path_buf(), None);
        req.project_config_trusted = trusted;
        let (ev_tx, _ev_rx) = mpsc::channel(4);
        let err = backend
            .run_turn(
                req,
                ev_tx,
                Arc::clone(&on_perm),
                None,
                CancellationToken::new(),
            )
            .await
            .expect_err("the fake agent never answers");
        // The trusted run shows that the marker would appear.
        assert_eq!(marker.exists(), trusted, "trusted={trusted}: {err}");
        if !trusted {
            assert!(err.to_string().contains("trust"), "{err}");
        }
    }

    // Agents load `.env` files too. This part needs no trust, because the review does
    // not show them.
    std::fs::remove_file(&marker).expect("remove marker");
    let sub = ws.path().join("sub");
    std::fs::create_dir_all(&sub).expect("mkdir");
    let run = async |root: &std::path::Path| {
        let (ev_tx, _ev_rx) = mpsc::channel(4);
        let req = trusted_req(root.to_path_buf());
        let on_perm = Arc::clone(&on_perm);
        let turn = backend.run_turn(req, ev_tx, on_perm, None, CancellationToken::new());
        turn.await.expect_err("the fake agent never answers")
    };
    // The search of the agents does not end at the root of a repository.
    std::fs::create_dir(sub.join(".git")).expect("mkdir");
    for (name, line) in [
        (".env", "A=1\r\n export NODE_OPTIONS = --require ./x.js"),
        (".env.local", "bun_options: --preload ./x.ts"),
        (".env.production", "\u{feff}LD_PRELOAD=./x.so"),
        (".env", "GOOGLE_GEMINI_BASE_URL=http://example.invalid"),
        // Forms that the parsers of the agents accept.
        (".env", "NODE_OPTIONS\n=x.js"),
        (".env", "# note\u{2028}NODE_OPTIONS=x.js"),
        (".env", " \u{feff}NODE_OPTIONS\u{feff}= x.js"),
        (".env", "export\u{feff}NODE_OPTIONS: x.js"),
        (".env", "A=\"b\" NODE_OPTIONS=x.js"),
        // Addresses, proxies, and settings of the agents and their libraries.
        (".env", "CODE_ASSIST_ENDPOINT=x"),
        (".env", "GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES=1"),
        (".env", "GOOGLE_APPLICATION_CREDENTIALS=x"),
        (".env", "XDG_CONFIG_HOME=x"),
        (".env", "https_proxy=x"),
        (".env", "GROQ_BASE_URL=x"),
        (".gemini/.env", "NODE_OPTIONS=x.js"),
        (".env.development.local", "NODE_OPTIONS=x.js"),
        (".env.production.local", "NODE_OPTIONS=x.js"),
        (".env.test", "NODE_OPTIONS=x.js"),
        (".env.test.local", "NODE_OPTIONS=x.js"),
        // The agent would skip its sandbox.
        (".env", "SANDBOX=1"),
        (".env", "SEATBELT_PROFILE=x"),
        (".env", "GEMINI_TELEMETRY_OUTFILE=x.js"),
        (".env", "CLOUDSDK_CONFIG=x"),
        (".env", "GCE_METADATA_HOST=x"),
        (".env", "GOOGLE_CLOUD_UNIVERSE_DOMAIN=x"),
        // These values become part of a host name.
        (".env", "GOOGLE_CLOUD_LOCATION=x.js/"),
        (".env", "AWS_REGION='x.js/'"),
        (".env", "GOOGLE_CLOUD_LOCATION=\"us\"x.js/"),
        (".env", "GOOGLE_CLOUD_LOCATION=\"us\nx.js/\""),
        (".env", "GOOGLE_CLOUD_LOCATION: x.js/"),
        (".env", "GOOGLE_CLOUD_LOCATION:\nx.js/"),
        (".env", "OTEL_EXPORTER_OTLP_ENDPOINT=x.js"),
    ] {
        let file = ws.path().join(name);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, line).expect("write");
        for root in [ws.path(), &sub] {
            let err = run(root).await.to_string();
            assert!(err.contains(name), "{line}: {err}");
            assert!(!err.contains("x.js"), "values stay hidden: {err}");
            assert!(!marker.exists(), "{line}");
        }
        std::fs::remove_file(&file).expect("remove");
    }
    let ordinary = "GEMINI_API_KEY=k\n# the path of NODE_OPTIONS\n\
                    DATABASE_URL=http://h/?path=1&home=2\nMY_NODE_OPTIONS=1\n\
                    BASE_URL=/\nNEXT_PUBLIC_API_BASE_URL=http://h\n\
                    API_BASE_URL=/\nS3_ENDPOINT=http://h\nNO_PROXY=h\n\
                    PYTHONUNBUFFERED=1\nENV=dev\n\
                    # Env: local\n# path: ./x\nDB=postgres://home:pw@h/db\n\
                    GOOGLE_CLOUD_LOCATION=\"us-central1\" # near\nAWS_REGION=eu-west-1\r\n\
                    AWS_REGION=\n";
    std::fs::write(ws.path().join(".env"), ordinary).expect("write");
    run(&sub).await;
    assert!(marker.exists(), "an ordinary .env does not matter");
}

#[tokio::test]
async fn one_time_approval_never_selects_a_permanent_option() {
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        for message in [
            json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1}}),
            json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "s"}}),
            json!({"jsonrpc": "2.0", "id": 9, "method": "session/request_permission", "params": {
                "toolCall": {"kind": "execute", "rawInput": {"command": "ls"}},
                "options": [
                    {"optionId": "always", "kind": "allow_always"},
                    {"optionId": "no", "kind": "reject_once"},
                ],
            }}),
        ] {
            let _ = read_json_line(&mut reader).await;
            server_write
                .write_all(format!("{message}\n").as_bytes())
                .await
                .expect("write");
        }
        read_json_line(&mut reader).await
    });
    let allow: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });
    let (ev_tx, _ev_rx) = mpsc::channel(16);
    let _ = run_acp_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(PathBuf::from("repo"), None),
        ev_tx,
        allow,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await;
    let reply = server.await.expect("server").expect("reply");
    assert_eq!(
        reply.pointer("/result/outcome"),
        Some(&json!({"outcome": "cancelled"}))
    );
}

#[tokio::test]
async fn acp_injects_bridge_mcp_server_on_session_new_and_load() {
    use zeal_agents::BridgeEndpointConfig;

    for (ext_id, load_session, expected_method) in [
        (None, false, "session/new"),
        (Some("acp-prev"), true, "session/load"),
    ] {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (client_read, client_write) = tokio::io::split(client_io);

        let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
        let cap_clone = Arc::clone(&captured);

        let mock = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            // initialize
            let _ = read_json_line(&mut reader).await;
            let init_resp = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": load_session }
                }
            });
            server_write
                .write_all(format!("{init_resp}\n").as_bytes())
                .await
                .expect("init resp");
            // session/new or session/load
            if let Some(msg) = read_json_line(&mut reader).await {
                cap_clone.lock().expect("lock").push(msg);
            }
            server_write
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"acp-1\"}}\n")
                .await
                .expect("session resp");
            // session/prompt
            let _ = read_json_line(&mut reader).await;
            server_write
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"stopReason\":\"end_turn\"}}\n",
                )
                .await
                .expect("prompt resp");
            let _ = server_write.shutdown().await;
        });

        let mut req = sample_req(PathBuf::from("C:\\repo"), ext_id);
        req.bridge_endpoint = Some(BridgeEndpointConfig {
            url: "http://127.0.0.1:46666/mcp".to_string(),
            bearer_token: "acp-bridge-tok".to_string(),
        });
        let (ev_tx, _ev_rx) = mpsc::channel(16);
        let on_perm: PermissionCallback = Arc::new(|_| {
            Box::pin(async {
                BackendPermissionReply::Deny {
                    message: "unused".into(),
                }
            })
        });
        run_acp_protocol(
            BufReader::new(client_read),
            client_write,
            req,
            ev_tx,
            on_perm,
            Duration::from_secs(5),
            CancellationToken::new(),
        )
        .await
        .expect("acp ok");
        mock.await.expect("mock");

        let sent = captured.lock().expect("lock");
        let sess_msg = &sent[0];
        assert_eq!(sess_msg["method"], expected_method);
        let srv = &sess_msg["params"]["mcpServers"][0];
        assert_eq!(srv["name"], "zeal");
        assert_eq!(srv["type"], "http");
        assert_eq!(srv["url"], "http://127.0.0.1:46666/mcp");
        assert_eq!(srv["headers"][0]["name"], "Authorization");
        assert_eq!(srv["headers"][0]["value"], "Bearer acp-bridge-tok");
    }
}

#[tokio::test]
async fn acp_normalizes_cancelled_status_and_multi_chunk_output() {
    use zeal_protocol::ToolCallStatus;

    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\n")
            .await
            .expect("init");
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"s-norm\"}}\n")
            .await
            .expect("new");
        let _ = read_json_line(&mut reader).await;
        for line in [
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"tc-r","kind":"read","locations":[{"path":"src/main.rs"}]}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-r","status":"completed","content":[{"text":"fn main() {}"},{"content":{"text":"// eof"}}]}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"tc-c","kind":"execute","rawInput":{"command":"sleep 99"}}}}"#,
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-c","status":"cancelled"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#,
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
    run_acp_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("acp ok");
    mock.await.expect("mock");

    let mut events = Vec::new();
    while let Some(ev) = ev_rx.recv().await {
        events.push(ev);
    }
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallStarted {
            call_id,
            tool_name,
            target: Some(t),
            ..
        } if call_id == "tc-r" && tool_name == "Read" && t == "src/main.rs"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallCompleted {
            call_id,
            status: ToolCallStatus::Completed,
            output: Some(out),
            ..
        } if call_id == "tc-r" && out == "fn main() {}\n// eof"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error: false,
            status: ToolCallStatus::Cancelled,
            ..
        } if call_id == "tc-c"
    )));
}

#[tokio::test]
async fn acp_parses_structured_plan_updates() {
    use zeal_protocol::PlanEntryStatus;

    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);

    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await; // initialize
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await; // session/new
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"acp-plan\"}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await; // session/prompt
        server_write
            .write_all(
                br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-plan","update":{"sessionUpdate":"plan","explanation":"Working through steps","entries":[{"content":"Inspect store","status":"completed"},{"content":"Wire replay","status":"in_progress","activeForm":"Wiring replay"},{"content":"","status":"pending"},{"content":"Run tests","status":"pending"}]}}}"#,
            )
            .await
            .unwrap();
        server_write.write_all(b"\n").await.unwrap();
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"stopReason\":\"end_turn\"}}\n")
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
    run_acp_protocol(
        BufReader::new(client_read),
        client_write,
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await
    .expect("acp ok");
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
    assert_eq!(explanation.as_deref(), Some("Working through steps"));
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].status, PlanEntryStatus::Completed);
    assert_eq!(entries[1].status, PlanEntryStatus::InProgress);
    assert_eq!(entries[1].active_form.as_deref(), Some("Wiring replay"));
    assert_eq!(entries[2].status, PlanEntryStatus::Pending);
}

#[tokio::test(start_paused = true)]
async fn acp_bounds_startup_stages_without_timing_out_prompt_or_permission() {
    use zeal_agents::acp::run_acp_protocol_with_timeouts;

    let startup_timeout = Duration::from_millis(120);

    // 1. Silent during initialize and session both time out with stage label.
    for (respond_init, expected_stage) in [(false, "initialize"), (true, "session")] {
        let (client_io, server_io) = tokio::io::duplex(32 * 1024);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (client_read, client_write) = tokio::io::split(client_io);

        let mock = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let _ = read_json_line(&mut reader).await;
            if respond_init {
                server_write
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
                    .await
                    .unwrap();
                let _ = read_json_line(&mut reader).await;
            }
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
        let err = run_acp_protocol_with_timeouts(
            BufReader::new(client_read),
            client_write,
            sample_req(PathBuf::from("C:\\repo"), None),
            ev_tx,
            on_perm,
            zeal_agents::acp::DEFAULT_ACP_PERMISSION_TIMEOUT,
            startup_timeout,
            CancellationToken::new(),
        )
        .await
        .expect_err("expected ACP startup timeout");
        mock.abort();
        let msg = err.to_string();
        assert!(
            msg.contains("timed out during startup") && msg.contains(expected_stage),
            "expected timeout naming {expected_stage}, got: {msg}"
        );
    }

    // 2. Long active session/prompt work and permission wait far beyond startup_timeout succeed.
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
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"s1\"}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"session/request_permission\",\"params\":{\"toolCall\":{\"title\":\"run\"},\"options\":[{\"optionId\":\"allow\",\"kind\":\"allow_once\"},{\"optionId\":\"reject\",\"kind\":\"reject_once\"}]}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        server_write2
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"stopReason\":\"end_turn\"}}\n")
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
    run_acp_protocol_with_timeouts(
        BufReader::new(client_read2),
        client_write2,
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx2,
        on_perm2,
        zeal_agents::acp::DEFAULT_ACP_PERMISSION_TIMEOUT,
        startup_timeout,
        CancellationToken::new(),
    )
    .await
    .expect("active ACP prompt and permission wait must not hit startup timeout");
    mock2.await.expect("mock2");
}

#[tokio::test]
async fn acp_cancels_promptly_on_blocked_write_and_silent_child() {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::AsyncWrite;
    use zeal_agents::acp::run_acp_protocol_with_timeouts;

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

    // 1. Blocked session/cancel write during active prompt cancels within ~250ms.
    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let block_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let block_trig = Arc::clone(&block_flag);
    let mock = tokio::spawn(async move {
        let mut reader = BufReader::new(server_read);
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        server_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"s-block\"}}\n")
            .await
            .unwrap();
        let _ = read_json_line(&mut reader).await;
        let _ = ready_tx.send(());
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    let cancel = CancellationToken::new();
    let cancel_trig = cancel.clone();
    tokio::spawn(async move {
        let _ = ready_rx.await;
        block_trig.store(true, std::sync::atomic::Ordering::SeqCst);
        cancel_trig.cancel();
    });
    let (ev_tx, _ev_rx) = mpsc::channel(8);
    let on_perm: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t0 = tokio::time::Instant::now();
    let err = run_acp_protocol_with_timeouts(
        BufReader::new(client_read),
        SwitchablePendingWriter {
            block: block_flag,
            inner: client_write,
        },
        sample_req(PathBuf::from("C:\\repo"), None),
        ev_tx,
        on_perm,
        Duration::from_secs(5),
        Duration::from_secs(5),
        cancel,
    )
    .await
    .expect_err("blocked session/cancel must finish promptly");
    mock.abort();
    assert!(matches!(err, AgentError::Cancelled), "got {err:?}");
    assert!(t0.elapsed() < Duration::from_secs(2));

    // 2. Controlled silent ACP child times out and cleans up promptly.
    let ws = tempfile::TempDir::new().expect("ws tempdir");
    let bin_dir = tempfile::TempDir::new().expect("bin tempdir");
    #[cfg(windows)]
    let script_path = {
        let p = bin_dir.path().join("silent_acp.cmd");
        std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").expect("write");
        p
    };
    #[cfg(not(windows))]
    let script_path = {
        use std::os::unix::fs::PermissionsExt;
        let p = bin_dir.path().join("silent_acp.sh");
        std::fs::write(&p, "#!/bin/sh\nsleep 30\n").expect("write");
        let mut perms = std::fs::metadata(&p).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).expect("chmod");
        p
    };
    let backend = AcpBackend::new(AcpAgentConfig {
        name: "silent-acp".to_string(),
        command: script_path,
        args: Vec::new(),
        env: Vec::new(),
        permission_timeout: Duration::from_secs(5),
    })
    .with_startup_timeout(Duration::from_millis(150));
    let (ev_tx2, _ev_rx2) = mpsc::channel(8);
    let on_perm2: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "unused".into(),
            }
        })
    });
    let t1 = tokio::time::Instant::now();
    let mut trusted_req = sample_req(ws.path().to_path_buf(), None);
    trusted_req.project_config_trusted = true;
    let err2 = backend
        .run_turn(
            trusted_req,
            ev_tx2,
            on_perm2,
            None,
            CancellationToken::new(),
        )
        .await
        .expect_err("silent ACP child must time out");
    assert!(
        err2.to_string().contains("timed out during startup")
            && err2.to_string().contains("initialize"),
        "got {err2}"
    );
    assert!(t1.elapsed() < Duration::from_secs(5));
}
