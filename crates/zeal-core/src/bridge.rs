//! Capability-scoped Internal MCP Bridge (D18).
//!
//! Exposes Zeal's internal orchestration and intelligence tools (`zeal_spawn_agent`,
//! `zeal_message_agent`, `zeal_repo_map`, `zeal_lsp_diagnostics`, `zeal_memory_search`,
//! `zeal_memory_save`, and enabled plugin tools) over a loopback-only HTTP/1.1
//! JSON-RPC 2.0 endpoint authenticated by per-agent 256-bit bearer tokens verified in
//! constant time.

use crate::CoreError;
use rand::RngCore;
use rand::rngs::OsRng;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zeal_agents::ToolImage;
use zeal_protocol::AutonomyMode;

/// Maximum allowed HTTP request header section size (16 KiB).
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// Maximum allowed HTTP request body size (1 MiB).
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Maximum time allowed to read a single HTTP request from a client.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Default maximum delegation depth for root agent sessions.
pub const DEFAULT_MAX_DELEGATION_DEPTH: u8 = 3;

/// Immutable capability scope bound to an issued [`BridgeToken`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCapability {
    pub agent_id: String,
    pub session_id: String,
    pub workspace_root: PathBuf,
    pub worktree_path: Option<PathBuf>,
    pub autonomy_mode: AutonomyMode,
    pub depth: u8,
    pub max_depth: u8,
    pub enabled_plugins: HashSet<String>,
}

/// 256-bit random bearer token authenticating a single agent against the
/// [`InternalMcpBridge`]. Its `Debug` implementation always redacts the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct BridgeToken(String);

impl BridgeToken {
    /// Generates a new cryptographically random 256-bit hex token.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Self(hex_encode(&bytes))
    }

    /// Returns the raw bearer token value. Never log or print this string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for BridgeToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BridgeToken(\"<redacted>\")")
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_bytes(input: &str) -> [u8; 32] {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

const fn autonomy_rank(mode: AutonomyMode) -> u8 {
    match mode {
        AutonomyMode::Plan => 0,
        AutonomyMode::Supervised => 1,
        AutonomyMode::AutoWorkspace => 2,
        AutonomyMode::Yolo => 3,
    }
}

/// Registry storing SHA-256 hashes of active [`BridgeToken`]s mapped to their
/// immutable [`AgentCapability`] descriptors. Plaintext tokens are never retained.
#[derive(Default)]
pub struct CapabilityRegistry {
    entries: Mutex<HashMap<[u8; 32], AgentCapability>>,
}

impl CapabilityRegistry {
    /// Creates an empty [`CapabilityRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Issues a fresh 256-bit [`BridgeToken`] bound to `cap` and returns it.
    pub fn issue(&self, cap: AgentCapability) -> BridgeToken {
        let token = BridgeToken::generate();
        let hash = sha256_bytes(token.as_str());
        if let Ok(mut map) = self.entries.lock() {
            map.insert(hash, cap);
        }
        token
    }

    /// Verifies `token` in constant time across all active entries without
    /// short-circuiting. Returns the bound [`AgentCapability`] if valid.
    #[must_use]
    pub fn verify(&self, token: &str) -> Option<AgentCapability> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return None;
        }
        let candidate_hash = sha256_bytes(trimmed);
        let map = self.entries.lock().ok()?;
        let mut matched: Option<AgentCapability> = None;
        for (stored_hash, cap) in map.iter() {
            if bool::from(stored_hash.ct_eq(&candidate_hash)) {
                matched = Some(cap.clone());
            }
        }
        matched
    }

    /// Immediately revokes all bearer tokens bound to `agent_id`.
    pub fn revoke(&self, agent_id: &str) {
        if let Ok(mut map) = self.entries.lock() {
            map.retain(|_, cap| cap.agent_id != agent_id);
        }
    }

    /// Returns `true` if any active token is currently bound to `agent_id`.
    #[must_use]
    pub fn is_active(&self, agent_id: &str) -> bool {
        self.entries
            .lock()
            .map(|map| map.values().any(|cap| cap.agent_id == agent_id))
            .unwrap_or(false)
    }

    /// Derives a monotonically attenuated child capability from `parent` (D18).
    ///
    /// Rejects privilege escalation of autonomy mode, enabling plugins absent from
    /// `parent`, or exceeding `parent.max_depth`.
    pub fn attenuate(
        parent: &AgentCapability,
        child_agent_id: String,
        child_worktree_path: Option<PathBuf>,
        requested_mode: AutonomyMode,
        requested_plugins: &HashSet<String>,
    ) -> Result<AgentCapability, CoreError> {
        if parent.depth >= parent.max_depth {
            return Err(CoreError::InvalidData(format!(
                "delegation depth limit reached ({}/{})",
                parent.depth, parent.max_depth
            )));
        }
        if autonomy_rank(requested_mode) > autonomy_rank(parent.autonomy_mode) {
            return Err(CoreError::InvalidData(format!(
                "cannot elevate child autonomy mode from {:?} to {:?}",
                parent.autonomy_mode, requested_mode
            )));
        }
        if !requested_plugins.is_subset(&parent.enabled_plugins) {
            return Err(CoreError::InvalidData(
                "cannot grant child agent plugins not enabled on parent".to_string(),
            ));
        }

        Ok(AgentCapability {
            agent_id: child_agent_id,
            session_id: parent.session_id.clone(),
            workspace_root: parent.workspace_root.clone(),
            worktree_path: child_worktree_path,
            autonomy_mode: requested_mode,
            depth: parent.depth.saturating_add(1),
            max_depth: parent.max_depth,
            enabled_plugins: requested_plugins.clone(),
        })
    }
}

/// Result of one bridge tool call.
#[derive(Debug, Clone, PartialEq)]
pub struct BridgeToolOutput {
    pub value: Value,
    /// Picture returned next to the value, as MCP `image` content.
    pub image: Option<ToolImage>,
}

impl From<Value> for BridgeToolOutput {
    fn from(value: Value) -> Self {
        Self { value, image: None }
    }
}

/// Dispatcher executing authenticated Internal MCP Bridge tool invocations.
pub trait BridgeDispatcher: Send + Sync {
    /// Executes a single MCP tool call on behalf of the agent identified by `cap`.
    fn call_tool<'a>(
        &'a self,
        cap: &'a AgentCapability,
        tool_name: &'a str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeToolOutput, String>> + Send + 'a>>;

    /// Like [`Self::call_tool`] for a call that can wait for the user. `client_gone` is
    /// cancelled when the agent stops waiting for the reply; the call still runs to its end.
    fn call_tool_cancellable<'a>(
        &'a self,
        cap: &'a AgentCapability,
        tool_name: &'a str,
        args: Value,
        client_gone: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeToolOutput, String>> + Send + 'a>> {
        drop(client_gone);
        self.call_tool(cap, tool_name, args)
    }

    /// Returns additional MCP tool definitions (e.g. from enabled plugins) visible to `cap`.
    fn extra_tools(&self, cap: &AgentCapability) -> Vec<Value>;
}

/// Loopback HTTP/1.1 MCP server enforcing D18 bearer authentication, anti-SSRF
/// `Origin`/`Host` validation, and defense-in-depth privilege guards.
pub struct InternalMcpBridge {
    endpoint_url: String,
    port: u16,
    cancel: CancellationToken,
}

impl InternalMcpBridge {
    /// Starts the Internal MCP Bridge bound to `127.0.0.1:0` and runs until
    /// `cancel` is triggered.
    pub async fn start(
        registry: Arc<CapabilityRegistry>,
        dispatcher: Arc<dyn BridgeDispatcher>,
        cancel: CancellationToken,
    ) -> Result<Self, CoreError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|source| CoreError::Io { path: None, source })?;
        let port = listener
            .local_addr()
            .map_err(|source| CoreError::Io { path: None, source })?
            .port();
        let endpoint_url = format!("http://127.0.0.1:{port}/mcp");
        let accept_cancel = cancel.child_token();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = accept_cancel.cancelled() => {
                        debug!("internal MCP bridge shutting down");
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let registry = Arc::clone(&registry);
                                let dispatcher = Arc::clone(&dispatcher);
                                let conn_cancel = accept_cancel.child_token();
                                tokio::spawn(async move {
                                    if let Err(err) =
                                        handle_http_connection(stream, registry, dispatcher, conn_cancel).await
                                    {
                                        debug!(error = %err, "internal MCP bridge connection error");
                                    }
                                });
                            }
                            Err(err) => {
                                warn!(error = %err, "internal MCP bridge accept error");
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            endpoint_url,
            port,
            cancel,
        })
    }

    /// Returns the loopback MCP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    #[must_use]
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    /// Returns the bound ephemeral TCP port on `127.0.0.1`.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Signals the bridge listener to stop accepting new connections.
    pub fn shutdown(&self) {
        self.cancel.cancel();
    }
}

impl Drop for InternalMcpBridge {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(
    stream: &mut TcpStream,
) -> Result<ParsedHttpRequest, (u16, &'static str)> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err((431, "request headers too large"));
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|_| (400, "read error"))?;
        if n == 0 {
            return Err((400, "incomplete HTTP request"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header_bytes = &buf[..header_end];
    let header_str =
        std::str::from_utf8(header_bytes).map_err(|_| (400, "invalid utf-8 headers"))?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().ok_or((400, "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or((400, "missing method"))?.to_string();
    let path = parts.next().ok_or((400, "missing path"))?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_string();
            // Reject duplicate security-sensitive headers to prevent request smuggling.
            if matches!(key.as_str(), "host" | "content-length" | "authorization")
                && headers.contains_key(&key)
            {
                return Err((400, "duplicate header rejected"));
            }
            headers.insert(key, val);
        }
    }

    if headers.contains_key("transfer-encoding") {
        return Err((501, "Transfer-Encoding is not supported"));
    }

    let content_length = match headers.get("content-length") {
        None => 0,
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| (400, "invalid Content-Length header"))?,
    };
    if content_length > MAX_BODY_BYTES {
        return Err((413, "request body too large"));
    }

    let body_start = header_end + 4;
    let mut body = Vec::with_capacity(content_length);
    if buf.len() > body_start {
        body.extend_from_slice(&buf[body_start..]);
    }
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(chunk.len());
        let n = stream
            .read(&mut chunk[..to_read])
            .await
            .map_err(|_| (400, "body read error"))?;
        if n == 0 {
            return Err((400, "truncated request body"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);

    Ok(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    let bare = if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some((ip, rest)) = after_open.split_once(']') else {
            return false;
        };
        if !rest.is_empty() {
            let Some(port) = rest.strip_prefix(':') else {
                return false;
            };
            if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
        }
        ip
    } else if let Some((name, port)) = trimmed.split_once(':') {
        if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        name
    } else {
        trimmed
    };
    bare.eq_ignore_ascii_case("127.0.0.1")
        || bare.eq_ignore_ascii_case("localhost")
        || bare == "::1"
}

fn extract_bearer_token(headers: &HashMap<String, String>) -> Option<&str> {
    let value = headers.get("authorization")?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let trimmed = token.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    payload: &Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    write_http_response(stream, status, reason, "application/json", &body).await
}

async fn handle_http_connection(
    mut stream: TcpStream,
    registry: Arc<CapabilityRegistry>,
    dispatcher: Arc<dyn BridgeDispatcher>,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    let req = tokio::select! {
        () = cancel.cancelled() => return Ok(()),
        res = tokio::time::timeout(REQUEST_READ_TIMEOUT, read_http_request(&mut stream)) => {
            match res {
                Ok(Ok(req)) => req,
                Ok(Err((code, msg))) => {
                    return write_json_response(
                        &mut stream,
                        code,
                        status_reason(code),
                        &json!({ "error": msg }),
                    ).await;
                }
                Err(_) => {
                    return write_json_response(
                        &mut stream,
                        408,
                        "Request Timeout",
                        &json!({ "error": "request timed out" }),
                    ).await;
                }
            }
        }
    };

    // Anti-SSRF: reject any request carrying a browser Origin header.
    if req.headers.contains_key("origin") {
        return write_json_response(
            &mut stream,
            403,
            "Forbidden",
            &json!({ "error": "Origin header rejected by Internal MCP Bridge" }),
        )
        .await;
    }

    // Anti-DNS-rebinding: reject non-loopback Host headers when present.
    if let Some(host) = req.headers.get("host")
        && !is_loopback_host(host)
    {
        return write_json_response(
            &mut stream,
            403,
            "Forbidden",
            &json!({ "error": "non-loopback Host header rejected" }),
        )
        .await;
    }

    // Require a valid, non-revoked bearer token on every request (D18).
    let Some(token) = extract_bearer_token(&req.headers) else {
        return write_json_response(
            &mut stream,
            401,
            "Unauthorized",
            &json!({ "error": "missing bearer token" }),
        )
        .await;
    };
    let Some(cap) = registry.verify(token) else {
        return write_json_response(
            &mut stream,
            401,
            "Unauthorized",
            &json!({ "error": "invalid or revoked bearer token" }),
        )
        .await;
    };

    if req.method != "POST" {
        return write_json_response(
            &mut stream,
            405,
            "Method Not Allowed",
            &json!({ "error": "only POST is supported" }),
        )
        .await;
    }

    let path_only = req.path.split('?').next().unwrap_or(req.path.as_str());
    if path_only != "/mcp" && path_only != "/" {
        return write_json_response(
            &mut stream,
            404,
            "Not Found",
            &json!({ "error": "unknown bridge endpoint" }),
        )
        .await;
    }

    let rpc: Value = match serde_json::from_slice(&req.body) {
        Ok(val) => val,
        Err(err) => {
            return write_json_response(
                &mut stream,
                400,
                "Bad Request",
                &json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                }),
            )
            .await;
        }
    };

    let id = rpc.get("id").cloned().unwrap_or(Value::Null);
    let method = rpc.get("method").and_then(Value::as_str).unwrap_or("");
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "zeal-internal-bridge", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "notifications/initialized" => {
            return write_http_response(&mut stream, 202, "Accepted", "application/json", b"")
                .await;
        }
        "tools/list" => {
            let mut tools = builtin_bridge_tools();
            tools.extend(dispatcher.extra_tools(&cap));
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(err_msg) = enforce_bridge_guard(&cap, name, &args) {
                tool_error_response(id, &err_msg)
            } else {
                let outcome = if name.starts_with("zeal_browser_") {
                    let gone = CancellationToken::new();
                    let call = dispatcher.call_tool_cancellable(&cap, name, args, gone.clone());
                    tokio::pin!(call);
                    let mut probe = [0u8; 64];
                    loop {
                        tokio::select! {
                            outcome = &mut call => break outcome,
                            read = stream.read(&mut probe), if !gone.is_cancelled() => {
                                if matches!(read, Ok(0) | Err(_)) {
                                    gone.cancel();
                                }
                            }
                        }
                    }
                } else {
                    dispatcher.call_tool(&cap, name, args).await
                };
                match outcome {
                    Ok(BridgeToolOutput { value, image }) => {
                        let text = serde_json::to_string_pretty(&value)
                            .unwrap_or_else(|_| value.to_string());
                        let mut content = vec![json!({ "type": "text", "text": text })];
                        if let Some(image) = image {
                            content.push(json!({
                                "type": "image",
                                "mimeType": image.media_type,
                                "data": image.data_base64,
                            }));
                        }
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": content,
                                "structuredContent": value,
                                "isError": false
                            }
                        })
                    }
                    Err(err_msg) => tool_error_response(id, &err_msg),
                }
            }
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("unknown method '{other}'") }
        }),
    };

    write_json_response(&mut stream, 200, "OK", &response).await
}

fn tool_error_response(id: Value, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{ "type": "text", "text": message }],
            "isError": true
        }
    })
}

/// Hard defense-in-depth guards enforced by the bridge before dispatching any tool call.
fn enforce_bridge_guard(cap: &AgentCapability, tool_name: &str, args: &Value) -> Option<String> {
    match tool_name {
        "zeal_memory_save" => {
            if let Some(scope) = args.get("scope").and_then(Value::as_str)
                && !scope.eq_ignore_ascii_case("workspace")
            {
                return Some(
                    "zeal_memory_save over Internal MCP Bridge only permits 'workspace' scope"
                        .to_string(),
                );
            }
            None
        }
        "zeal_message_agent" => {
            if cap.depth >= cap.max_depth {
                return Some(format!(
                    "delegation depth limit reached ({}/{})",
                    cap.depth, cap.max_depth
                ));
            }
            None
        }
        "zeal_spawn_agent" => {
            if cap.depth >= cap.max_depth {
                return Some(format!(
                    "delegation depth limit reached ({}/{})",
                    cap.depth, cap.max_depth
                ));
            }
            let read_only = args
                .get("read_only")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if !read_only && cap.autonomy_mode == AutonomyMode::Plan {
                return Some(
                    "privilege attenuation error: Plan-mode parent cannot spawn a writing child"
                        .to_string(),
                );
            }
            None
        }
        _ => None,
    }
}

fn status_reason(code: u16) -> &'static str {
    match code {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        _ => "Error",
    }
}

/// Built-in MCP tool descriptors exposed by the Internal MCP Bridge.
#[must_use]
pub fn builtin_bridge_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "zeal_spawn_agent",
            "description": "Spawn a delegated child subagent on any registered backend under monotonic privilege attenuation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "backend": { "type": "string", "enum": ["native", "claude", "codex", "acp", "echo"] },
                    "model": { "type": "string" },
                    "acp_agent": { "type": "string" },
                    "read_only": { "type": "boolean" }
                },
                "required": ["prompt", "backend"]
            }
        }),
        json!({
            "name": "zeal_message_agent",
            "description": "Send a follow-up message to an active child subagent owned by this session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string" },
                    "message": { "type": "string" }
                },
                "required": ["agent_id", "message"]
            }
        }),
        json!({
            "name": "zeal_repo_map",
            "description": "Return a ranked tree-sitter symbol map of the active workspace.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_chars": { "type": "integer" }
                }
            }
        }),
        json!({
            "name": "zeal_lsp_diagnostics",
            "description": "Return current language-server diagnostics for a file in the active workspace.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "zeal_memory_search",
            "description": "Search persisted global and workspace memories via FTS5.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "zeal_memory_save",
            "description": "Save a workspace-scoped memory entry tagged with external_tainted provenance.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["workspace"] },
                    "content": { "type": "string" }
                },
                "required": ["content"]
            }
        }),
    ]
}
