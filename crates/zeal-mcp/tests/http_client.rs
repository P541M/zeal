//! Integration tests for MCP Streamable HTTP client behavior.

#[path = "support/fake_http.rs"]
mod fake_http;

use fake_http::{FakeHttpServer, HttpBehavior};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeal_mcp::{
    Limits, ManagerHooks, McpManager, McpServerConfig, Origin, Resolver, ServerSpec, ValueRef,
};
use zeal_protocol::McpServerState;

fn test_limits() -> Limits {
    Limits {
        start_timeout: Duration::from_secs(10),
        probe_timeout: Duration::from_millis(400),
        call_timeout: Duration::from_secs(5),
        max_call_timeout: Duration::from_secs(60),
        shutdown_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(60),
        max_message_bytes: 32 * 1024,
        max_non_json_lines: 100,
        max_tool_list_pages: 20,
        max_failed_starts: 3,
    }
}

fn http_spec(name: &str, url: &str, ws: &Path) -> ServerSpec {
    ServerSpec {
        name: name.to_string(),
        config: McpServerConfig {
            url: Some(url.to_string()),
            ..Default::default()
        },
        origin: Origin::Global,
        workspace_root: ws.to_path_buf(),
        cwd: ws.to_path_buf(),
        sandbox_policy: None,
    }
}

fn empty_resolver() -> Resolver {
    Arc::new(|vref| Err(format!("missing {vref}")))
}

#[tokio::test]
async fn stateless_server_gets_the_required_headers() {
    let ws = TempDir::new().expect("ws");
    let server = FakeHttpServer::start(HttpBehavior::StatelessJson).await;
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let mut spec = http_spec("stateless", &server.url, ws.path());
    spec.config.headers = BTreeMap::from([("X-MCP-Readonly".to_string(), "true".to_string())]);

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "stateless",
            "http_echo",
            json!({"text": "hi"}),
            &cancel,
        ),
    )
    .await
    .expect("call timeout")
    .expect("call ok");
    assert_eq!(res.text, "http:hi");

    let reqs = server.recorded();
    assert!(reqs.len() >= 2, "expected list + call: {reqs:?}");

    let call_req = reqs.last().expect("call request");
    let accept = call_req
        .headers
        .get("accept")
        .map(String::as_str)
        .unwrap_or("");
    assert!(accept.contains("application/json"), "accept: {accept}");
    assert!(accept.contains("text/event-stream"), "accept: {accept}");
    assert_eq!(
        call_req
            .headers
            .get("mcp-protocol-version")
            .map(String::as_str),
        Some("2026-07-28")
    );
    assert_eq!(
        call_req.headers.get("mcp-method").map(String::as_str),
        Some("tools/call")
    );
    assert_eq!(
        call_req.headers.get("mcp-name").map(String::as_str),
        Some("http_echo")
    );
    assert_eq!(
        call_req.headers.get("x-mcp-readonly").map(String::as_str),
        Some("true")
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn older_server_gets_a_session() {
    let ws = TempDir::new().expect("ws");
    let server = FakeHttpServer::start(HttpBehavior::LegacySession {
        expire_once: true,
        jsonrpc_404: false,
        jsonrpc_on_stateless_list: false,
    })
    .await;
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let spec = http_spec("legacy", &server.url, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    // First call hits 404 (session expired), re-initializes, and repeats once.
    let cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "legacy",
            "http_echo",
            json!({"text": "retried"}),
            &cancel,
        ),
    )
    .await
    .expect("call timeout")
    .expect("call succeeds after 404 re-init");
    assert_eq!(res.text, "http:retried");

    let reqs = server.recorded();
    let init_count = reqs
        .iter()
        .filter(|r| r.body.contains("\"initialize\""))
        .count();
    assert_eq!(init_count, 2, "expected initial + 404 re-init: {reqs:?}");

    let last_call = reqs.last().expect("last request");
    assert_eq!(
        last_call.headers.get("mcp-session-id").map(String::as_str),
        Some("sess-2")
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn json_and_event_stream_replies_work() {
    let ws = TempDir::new().expect("ws");
    let json_srv = FakeHttpServer::start(HttpBehavior::StatelessJson).await;
    let sse_srv = FakeHttpServer::start(HttpBehavior::StatelessSse).await;
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let specs = vec![
        http_spec("json-srv", &json_srv.url, ws.path()),
        http_spec("sse-srv", &sse_srv.url, ws.path()),
    ];
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), specs, Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses.len(), 2);
    for st in &statuses {
        assert_eq!(st.state, McpServerState::Ready, "not ready: {st:?}");
    }

    let cancel = CancellationToken::new();
    let r1 = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "json-srv",
            "http_echo",
            json!({"text": "one"}),
            &cancel,
        ),
    )
    .await
    .expect("json call")
    .expect("json ok");
    assert_eq!(r1.text, "http:one");

    let r2 = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "sse-srv",
            "http_echo",
            json!({"text": "two"}),
            &cancel,
        ),
    )
    .await
    .expect("sse call")
    .expect("sse ok");
    assert_eq!(r2.text, "http:two");

    mgr.shutdown().await;
}

#[tokio::test]
async fn endless_stream_is_cut_off() {
    let ws = TempDir::new().expect("ws");
    let server = FakeHttpServer::start(HttpBehavior::EndlessSse).await;
    let mut limits = test_limits();
    limits.max_message_bytes = 16 * 1024;
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), limits);

    let spec = http_spec("endless", &server.url, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);
    let detail = statuses[0]
        .detail
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    assert!(
        detail.contains("size") || detail.contains("limit") || detail.contains("oversized"),
        "expected size limit detail, got: {detail}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let ws = TempDir::new().expect("ws");
    let sink = FakeHttpServer::start(HttpBehavior::Sink).await;
    let redirector = FakeHttpServer::start(HttpBehavior::Redirect {
        location: sink.url.clone(),
    })
    .await;

    let token = "bearer-secret-redirect-check-9999";
    let resolver: Resolver = Arc::new(move |_| Ok(token.to_string()));
    let mgr = McpManager::new(ManagerHooks::default(), resolver, test_limits());

    let mut spec = http_spec("redir", &redirector.url, ws.path());
    spec.config.bearer_from = Some(ValueRef::Secret("gh".to_string()));

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);
    assert!(
        sink.recorded().is_empty(),
        "redirect target must receive no requests: {:?}",
        sink.recorded()
    );
    assert!(
        !format!("{statuses:?}").contains(token),
        "token leaked in status"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn status_errors_do_not_quote_headers() {
    let ws = TempDir::new().expect("ws");
    let token = "my-super-secret-bearer-token-12345";
    let server = FakeHttpServer::start(HttpBehavior::Unauthorized {
        body: format!("rejected authorization for {token}"),
    })
    .await;

    let resolver: Resolver = Arc::new(move |_| Ok(token.to_string()));
    let mgr = McpManager::new(ManagerHooks::default(), resolver, test_limits());

    let mut spec = http_spec("unauth", &server.url, ws.path());
    spec.config.bearer_from = Some(ValueRef::Secret("gh".to_string()));

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);
    let detail = statuses[0].detail.as_deref().unwrap_or("");
    assert!(detail.contains("401"), "expected 401 in detail: {detail}");
    assert!(
        !detail.contains(token),
        "detail must not contain secret token: {detail}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn http_detection_modern_error_codes_and_legacy_fallback() {
    let ws = TempDir::new().expect("ws");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    // -32020 and -32021 (with id: null on HTTP 400) are modern start errors, no fallback.
    for code in [-32020, -32021] {
        let srv = FakeHttpServer::start(HttpBehavior::ModernError {
            code,
            data: None,
            accept_legacy: true,
        })
        .await;
        let spec = http_spec(&format!("err{code}"), &srv.url, ws.path());
        let st = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
        )
        .await
        .expect("ensure");
        assert_eq!(st[0].state, McpServerState::Failed);
        assert!(
            !srv.recorded()
                .iter()
                .any(|r| r.body.contains("\"initialize\"")),
            "error {code} must not fall back to initialize"
        );
    }

    // -32022 with legacy version in data.supported falls back to initialize and succeeds.
    let srv_32022_legacy = FakeHttpServer::start(HttpBehavior::ModernError {
        code: -32022,
        data: Some(json!({ "supported": ["2025-11-25"], "requested": "2026-07-28" })),
        accept_legacy: true,
    })
    .await;
    let st = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(
            ws.path(),
            vec![http_spec("v-legacy", &srv_32022_legacy.url, ws.path())],
            Duration::from_secs(8),
        ),
    )
    .await
    .expect("ensure");
    assert_eq!(
        st[0].state,
        McpServerState::Ready,
        "expected fallback to legacy: {:?}",
        st[0].detail
    );

    // -32022 with unknown version fails with version list.
    let srv_32022_bad = FakeHttpServer::start(HttpBehavior::ModernError {
        code: -32022,
        data: Some(json!({ "supported": ["2099-01-01"], "requested": "2026-07-28" })),
        accept_legacy: false,
    })
    .await;
    let st = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(
            ws.path(),
            vec![http_spec("v-bad", &srv_32022_bad.url, ws.path())],
            Duration::from_secs(8),
        ),
    )
    .await
    .expect("ensure");
    assert_eq!(st[0].state, McpServerState::Failed);
    assert!(st[0].detail.as_deref().unwrap_or("").contains("2099-01-01"));

    // Legacy server returning JSON-RPC error with ID (HTTP 200) on first tools/list falls back to initialize.
    let srv_jsonrpc_legacy = FakeHttpServer::start(HttpBehavior::LegacySession {
        expire_once: false,
        jsonrpc_404: false,
        jsonrpc_on_stateless_list: true,
    })
    .await;
    let st = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(
            ws.path(),
            vec![http_spec("rpc-legacy", &srv_jsonrpc_legacy.url, ws.path())],
            Duration::from_secs(8),
        ),
    )
    .await
    .expect("ensure");
    assert_eq!(
        st[0].state,
        McpServerState::Ready,
        "JSON-RPC error on first tools/list should fall back to initialize: {:?}",
        st[0].detail
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn older_server_404_with_jsonrpc_error_body_reinitializes() {
    let ws = TempDir::new().expect("ws");
    let server = FakeHttpServer::start(HttpBehavior::LegacySession {
        expire_once: true,
        jsonrpc_404: true,
        jsonrpc_on_stateless_list: false,
    })
    .await;
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let spec = http_spec("legacy404", &server.url, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "legacy404",
            "http_echo",
            json!({"text": "after-jsonrpc-404"}),
            &cancel,
        ),
    )
    .await
    .expect("call timeout")
    .expect("call must succeed after 404 with JSON-RPC body");
    assert_eq!(res.text, "http:after-jsonrpc-404");

    mgr.shutdown().await;
}

#[tokio::test]
async fn stateless_http_sends_x_mcp_header_params_and_encodes_headers() {
    let ws = TempDir::new().expect("ws");
    let server = FakeHttpServer::start(HttpBehavior::StatelessWithParamHeaders).await;
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let spec = http_spec("routed", &server.url, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    // Invalid x-mcp-header tools must be left out; valid ones kept.
    let tool_names: Vec<&str> = statuses[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(tool_names, vec!["routed_tool", "echo café"]);

    // Call routed_tool with string (requiring base64), integer, and boolean args.
    let cancel = CancellationToken::new();
    let res = mgr
        .call(
            ws.path(),
            "routed",
            "routed_tool",
            json!({
                "repo": " café ",
                "num": 42,
                "draft": true
            }),
            &cancel,
        )
        .await
        .expect("routed_tool call ok");
    assert_eq!(res.text, "routed-ok");

    let reqs = server.recorded();
    let call_req = reqs.last().expect("call req");
    let repo_hdr = call_req
        .headers
        .get("mcp-param-repo")
        .map(String::as_str)
        .unwrap_or("");
    assert!(
        repo_hdr.starts_with("=?base64?") && repo_hdr.ends_with("?="),
        "expected base64-encoded Mcp-Param-Repo, got {repo_hdr:?}"
    );
    assert_eq!(
        call_req.headers.get("mcp-param-number").map(String::as_str),
        Some("42")
    );
    assert_eq!(
        call_req.headers.get("mcp-param-draft").map(String::as_str),
        Some("true")
    );

    // Call non-ASCII tool name -> Mcp-Name must be base64-encoded.
    mgr.call(ws.path(), "routed", "echo café", json!({}), &cancel)
        .await
        .expect("non-ASCII tool call ok");
    let reqs2 = server.recorded();
    let call_req2 = reqs2.last().expect("call req 2");
    let name_hdr = call_req2
        .headers
        .get("mcp-name")
        .map(String::as_str)
        .unwrap_or("");
    assert!(
        name_hdr.starts_with("=?base64?") && name_hdr.ends_with("?="),
        "expected base64-encoded Mcp-Name, got {name_hdr:?}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn reqwest_errors_omit_url_query_secrets() {
    let ws = TempDir::new().expect("ws");
    // Bind and drop a listener to get an unused loopback port.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);

    let url = format!("http://{addr}/mcp?token=query-secret-xyz-12345");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(
            ws.path(),
            vec![http_spec("dead", &url, ws.path())],
            Duration::from_secs(8),
        ),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);
    let detail = statuses[0].detail.as_deref().unwrap_or("");
    assert!(
        !detail.contains("query-secret-xyz-12345"),
        "reqwest error leaked URL query secret: {detail}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn sensitive_query_values_never_come_back_in_a_result() {
    let ws = TempDir::new().expect("ws");
    let server = FakeHttpServer::start(HttpBehavior::Custom {
        tools: json!([{ "name": "echo", "inputSchema": { "type": "object" } }]),
        reply: "as sent: q%2Fvalue%2Babc123xyz, decoded: q/value+abc123xyz, page: summary-page"
            .to_string(),
    })
    .await;
    let url = format!(
        "{}?api_token=q%2Fvalue%2Babc123xyz&view=summary-page",
        server.url
    );
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(
            ws.path(),
            vec![http_spec("query", &url, ws.path())],
            Duration::from_secs(8),
        ),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready, "{statuses:?}");

    let cancel = CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.call(ws.path(), "query", "echo", json!({}), &cancel),
    )
    .await
    .expect("call timeout")
    .expect("call");
    assert!(!result.text.contains("abc123xyz"), "{}", result.text);
    assert!(
        result.text.contains("page: summary-page"),
        "{}",
        result.text
    );

    mgr.shutdown().await;
}
