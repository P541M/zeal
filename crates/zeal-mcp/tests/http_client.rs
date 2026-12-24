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
    let server = FakeHttpServer::start(HttpBehavior::LegacySession { expire_once: true }).await;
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
