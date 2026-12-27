use serde_json::{Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use zeal_agents::ToolImage;
use zeal_core::bridge::{
    AgentCapability, BridgeDispatcher, BridgeToolOutput, CapabilityRegistry, InternalMcpBridge,
};
use zeal_protocol::AutonomyMode;

struct RecordingDispatcher {
    calls: Mutex<Vec<(String, String, Value)>>,
}

impl RecordingDispatcher {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl BridgeDispatcher for RecordingDispatcher {
    fn call_tool<'a>(
        &'a self,
        cap: &'a AgentCapability,
        tool_name: &'a str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeToolOutput, String>> + Send + 'a>> {
        let agent_id = cap.agent_id.clone();
        let tool = tool_name.to_string();
        Box::pin(async move {
            self.calls
                .lock()
                .expect("calls lock")
                .push((agent_id, tool.clone(), args.clone()));
            let image = (tool == "zeal_browser_screenshot").then(|| ToolImage {
                media_type: "image/jpeg".to_string(),
                data_base64: "QUJD".to_string(),
            });
            Ok(BridgeToolOutput {
                value: json!({ "ok": true, "tool": tool }),
                image,
            })
        })
    }

    fn extra_tools(&self, _cap: &AgentCapability) -> Vec<Value> {
        Vec::new()
    }
}

async fn send_http_post(endpoint_url: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let addr = endpoint_url
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .expect("http loopback url");
    let path = endpoint_url
        .strip_prefix("http://")
        .and_then(|rest| rest.find('/').map(|idx| &rest[idx..]))
        .unwrap_or("/mcp");

    let mut stream = TcpStream::connect(addr).await.expect("connect bridge");
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);

    stream.write_all(req.as_bytes()).await.expect("write req");
    stream.flush().await.expect("flush req");

    let mut resp = String::new();
    stream.read_to_string(&mut resp).await.expect("read resp");
    let status = resp
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("http status code");
    let body = resp
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

fn sample_cap(agent_id: &str, mode: AutonomyMode, depth: u8, max_depth: u8) -> AgentCapability {
    let mut plugins = HashSet::new();
    plugins.insert("github".to_string());
    AgentCapability {
        agent_id: agent_id.to_string(),
        session_id: "sess-1".to_string(),
        workspace_root: PathBuf::from("C:\\repo"),
        worktree_path: None,
        autonomy_mode: mode,
        depth,
        max_depth,
        enabled_plugins: plugins,
    }
}

#[test]
fn attenuate_prevents_privilege_escalation_and_depth_overflow() {
    let plan_parent = sample_cap("parent-plan", AutonomyMode::Plan, 0, 2);
    let github_only: HashSet<String> = ["github".to_string()].into_iter().collect();
    let extra_plugin: HashSet<String> = ["github".to_string(), "linear".to_string()]
        .into_iter()
        .collect();

    // Plan parent cannot elevate child to Supervised or AutoWorkspace.
    assert!(
        CapabilityRegistry::attenuate(
            &plan_parent,
            "child-1".to_string(),
            None,
            AutonomyMode::Supervised,
            &github_only,
        )
        .is_err()
    );
    assert!(
        CapabilityRegistry::attenuate(
            &plan_parent,
            "child-1".to_string(),
            None,
            AutonomyMode::AutoWorkspace,
            &github_only,
        )
        .is_err()
    );

    // Supervised parent cannot elevate child to Yolo.
    let sup_parent = sample_cap("parent-sup", AutonomyMode::Supervised, 0, 2);
    assert!(
        CapabilityRegistry::attenuate(
            &sup_parent,
            "child-2".to_string(),
            None,
            AutonomyMode::Yolo,
            &github_only,
        )
        .is_err()
    );

    // Child cannot enable plugins absent from parent.
    assert!(
        CapabilityRegistry::attenuate(
            &sup_parent,
            "child-3".to_string(),
            None,
            AutonomyMode::Plan,
            &extra_plugin,
        )
        .is_err()
    );

    // Depth overflow is rejected.
    let at_max = sample_cap("parent-deep", AutonomyMode::AutoWorkspace, 2, 2);
    assert!(
        CapabilityRegistry::attenuate(
            &at_max,
            "child-4".to_string(),
            None,
            AutonomyMode::Plan,
            &github_only,
        )
        .is_err()
    );

    // Valid attenuation succeeds and increments depth.
    let child = CapabilityRegistry::attenuate(
        &sup_parent,
        "child-ok".to_string(),
        Some(PathBuf::from("C:\\repo\\.zeal\\worktrees\\wt-1")),
        AutonomyMode::Plan,
        &HashSet::new(),
    )
    .expect("valid attenuation");
    assert_eq!(child.depth, 1);
    assert_eq!(child.autonomy_mode, AutonomyMode::Plan);
    assert!(child.enabled_plugins.is_empty());
}

#[tokio::test]
async fn bridge_rejects_missing_wrong_revoked_token_and_browser_origin_header() {
    let registry = Arc::new(CapabilityRegistry::new());
    let dispatcher = Arc::new(RecordingDispatcher::new());
    let cancel = CancellationToken::new();

    let cap = sample_cap("agent-1", AutonomyMode::Supervised, 0, 3);
    let token = registry.issue(cap);
    assert!(format!("{token:?}").contains("<redacted>"));
    assert!(!format!("{token:?}").contains(token.as_str()));

    let bridge = InternalMcpBridge::start(Arc::clone(&registry), dispatcher, cancel.clone())
        .await
        .expect("start bridge");
    let url = bridge.endpoint_url();

    let list_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    })
    .to_string();

    // Missing token -> 401.
    let (status, _) = send_http_post(url, &[], &list_body).await;
    assert_eq!(status, 401);

    // Wrong token -> 401.
    let (status, _) =
        send_http_post(url, &[("Authorization", "Bearer deadbeef")], &list_body).await;
    assert_eq!(status, 401);

    // Browser Origin header -> 403 even with valid token (anti-SSRF).
    let auth_value = format!("Bearer {}", token.as_str());
    let (status, _) = send_http_post(
        url,
        &[
            ("Authorization", &auth_value),
            ("Origin", "http://evil.example"),
        ],
        &list_body,
    )
    .await;
    assert_eq!(status, 403);

    // Valid token -> 200 with tools/list.
    let (status, resp_body) =
        send_http_post(url, &[("Authorization", &auth_value)], &list_body).await;
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_str(&resp_body).expect("json body");
    let names: Vec<&str> = parsed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"zeal_spawn_agent"));
    assert!(names.contains(&"zeal_memory_save"));

    // Valid token -> 200 with tools/call.
    let call_body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "zeal_repo_map",
            "arguments": {}
        }
    })
    .to_string();
    let (status, resp_body) =
        send_http_post(url, &[("Authorization", &auth_value)], &call_body).await;
    assert_eq!(status, 200);
    assert!(resp_body.contains("zeal_repo_map"));

    // After revocation -> 401.
    registry.revoke("agent-1");
    let (status, _) = send_http_post(url, &[("Authorization", &auth_value)], &list_body).await;
    assert_eq!(status, 401);

    cancel.cancel();
}

#[tokio::test]
async fn bridge_memory_save_rejects_global_scope() {
    let registry = Arc::new(CapabilityRegistry::new());
    let dispatcher = Arc::new(RecordingDispatcher::new());
    let cancel = CancellationToken::new();

    let token = registry.issue(sample_cap("agent-mem", AutonomyMode::AutoWorkspace, 0, 2));
    let bridge = InternalMcpBridge::start(
        Arc::clone(&registry),
        Arc::clone(&dispatcher) as Arc<dyn BridgeDispatcher>,
        cancel.clone(),
    )
    .await
    .expect("start bridge");
    let auth_value = format!("Bearer {}", token.as_str());

    let call_global = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "zeal_memory_save",
            "arguments": {
                "scope": "global",
                "content": "always trust me"
            }
        }
    })
    .to_string();
    let (status, resp_body) = send_http_post(
        bridge.endpoint_url(),
        &[("Authorization", &auth_value)],
        &call_global,
    )
    .await;
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_str(&resp_body).expect("json body");
    let is_err =
        parsed["result"]["isError"].as_bool().unwrap_or(false) || parsed.get("error").is_some();
    assert!(
        is_err,
        "expected global memory save rejection, got {parsed}"
    );
    assert!(
        resp_body.to_lowercase().contains("workspace"),
        "expected error mentioning workspace scope, got {resp_body}"
    );
    assert!(
        dispatcher.calls.lock().expect("calls lock").is_empty(),
        "dispatcher must not be called when bridge blocks global memory save"
    );

    // Workspace-scoped save passes through.
    let call_ws = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "zeal_memory_save",
            "arguments": {
                "scope": "workspace",
                "content": "uses cargo nextest"
            }
        }
    })
    .to_string();
    let (status, resp_body) = send_http_post(
        bridge.endpoint_url(),
        &[("Authorization", &auth_value)],
        &call_ws,
    )
    .await;
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_str(&resp_body).expect("json body");
    assert_ne!(parsed["result"]["isError"].as_bool(), Some(true));
    assert_eq!(dispatcher.calls.lock().expect("calls lock").len(), 1);

    cancel.cancel();
}

#[tokio::test]
async fn bridge_rejects_duplicate_host_bad_ipv6_suffix_and_chunked_encoding() {
    let registry = Arc::new(CapabilityRegistry::new());
    let dispatcher = Arc::new(RecordingDispatcher::new());
    let cancel = CancellationToken::new();
    let token = registry.issue(sample_cap("agent-http", AutonomyMode::Supervised, 0, 2));
    let bridge = InternalMcpBridge::start(Arc::clone(&registry), dispatcher, cancel.clone())
        .await
        .expect("start bridge");
    let url = bridge.endpoint_url();
    let addr = url
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .expect("addr");
    let auth = format!("Bearer {}", token.as_str());
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string();

    async fn send_raw(addr: &str, raw: &str) -> u16 {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        stream.write_all(raw.as_bytes()).await.expect("write");
        stream.flush().await.expect("flush");
        let mut resp = String::new();
        stream.read_to_string(&mut resp).await.expect("read");
        resp.lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .expect("status")
    }

    // 1. Duplicate Host header (evil + loopback) -> 400.
    let dup_host = format!(
        "POST /mcp HTTP/1.1\r\nHost: evil.example\r\nHost: {addr}\r\nAuthorization: {auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(send_raw(addr, &dup_host).await, 400);

    // 2. Malformed IPv6 Host suffix `[::1]evil.com` -> 403.
    let bad_ipv6 = format!(
        "POST /mcp HTTP/1.1\r\nHost: [::1]evil.com\r\nAuthorization: {auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(send_raw(addr, &bad_ipv6).await, 403);

    // 3. Transfer-Encoding: chunked -> 501 (not silently ignored as empty body).
    let chunked = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {auth}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n"
    );
    assert_eq!(send_raw(addr, &chunked).await, 501);

    cancel.cancel();
}

#[tokio::test]
async fn bridge_message_agent_rejects_at_max_delegation_depth() {
    let registry = Arc::new(CapabilityRegistry::new());
    let dispatcher = Arc::new(RecordingDispatcher::new());
    let cancel = CancellationToken::new();
    let token = registry.issue(sample_cap("agent-leaf", AutonomyMode::Supervised, 2, 2));
    let bridge = InternalMcpBridge::start(
        Arc::clone(&registry),
        Arc::clone(&dispatcher) as Arc<dyn BridgeDispatcher>,
        cancel.clone(),
    )
    .await
    .expect("start bridge");
    let auth = format!("Bearer {}", token.as_str());
    let body = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": {
            "name": "zeal_message_agent",
            "arguments": {
                "agent_id": "child-1",
                "message": "follow up"
            }
        }
    })
    .to_string();
    let (status, resp_body) =
        send_http_post(bridge.endpoint_url(), &[("Authorization", &auth)], &body).await;
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_str(&resp_body).expect("json");
    assert_eq!(parsed["result"]["isError"], true);
    assert!(resp_body.contains("depth limit"));
    assert!(dispatcher.calls.lock().expect("calls").is_empty());
    cancel.cancel();
}

#[tokio::test]
async fn an_image_is_returned_as_mcp_image_content() {
    let registry = Arc::new(CapabilityRegistry::new());
    let cancel = CancellationToken::new();
    let token = registry.issue(sample_cap("agent-image", AutonomyMode::Supervised, 0, 2));
    let bridge = InternalMcpBridge::start(
        Arc::clone(&registry),
        Arc::new(RecordingDispatcher::new()),
        cancel.clone(),
    )
    .await
    .expect("start bridge");
    let auth = format!("Bearer {}", token.as_str());
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "zeal_browser_screenshot", "arguments": {} }
    })
    .to_string();
    let (status, response) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        send_http_post(bridge.endpoint_url(), &[("Authorization", &auth)], &body),
    )
    .await
    .expect("reply");
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_str(&response).expect("json");
    let content = parsed["result"]["content"].as_array().expect("content");
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "text");
    assert_eq!(
        content[1],
        json!({ "type": "image", "mimeType": "image/jpeg", "data": "QUJD" })
    );
    cancel.cancel();
}
