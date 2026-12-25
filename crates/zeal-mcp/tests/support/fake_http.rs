//! Fake Streamable HTTP MCP server on loopback (`127.0.0.1:0`) for integration tests.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

#[allow(dead_code)]
#[derive(Clone)]
pub enum HttpBehavior {
    /// Strict modern stateless server (2026-07-28), responds with JSON.
    StatelessJson,
    /// Strict modern stateless server with the given tools; every call answers with `reply`.
    Custom { tools: Value, reply: String },
    /// Strict modern stateless server responding with `text/event-stream`.
    StatelessSse,
    /// Strict modern stateless server advertising tools with `x-mcp-header` annotations
    /// (both valid and invalid) and a non-ASCII tool name.
    StatelessWithParamHeaders,
    /// Legacy server requiring `initialize` + `Mcp-Session-Id`.
    /// If `expire_once` is true, returns 404 on the first `tools/call`.
    /// If `jsonrpc_404` is true, the 404 body is a JSON-RPC error with an ID.
    /// If `jsonrpc_on_stateless_list` is true, the first stateless `tools/list` gets HTTP 200 with `-32601`.
    LegacySession {
        expire_once: bool,
        jsonrpc_404: bool,
        jsonrpc_on_stateless_list: bool,
    },
    /// Modern server returning a specific JSON-RPC error code on `tools/list` (with `id: null`, HTTP 400).
    ModernError {
        code: i64,
        data: Option<Value>,
        /// If true and client falls back to `initialize`, accept it as legacy.
        accept_legacy: bool,
    },
    /// Streams an endless SSE body without finishing.
    EndlessSse,
    /// Returns 302 redirect to `location`.
    Redirect { location: String },
    /// Returns 401 with a body containing the given text.
    Unauthorized { body: String },
    /// Records requests and returns 200 OK empty JSON.
    Sink,
}

#[allow(dead_code)]
pub struct FakeHttpServer {
    pub url: String,
    pub requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: JoinHandle<()>,
}

fn validate_stateless_headers_and_meta(
    headers: &BTreeMap<String, String>,
    msg: &Value,
    rpc_method: &str,
) -> Result<(), (i64, String)> {
    // Check required HTTP headers (-32020 on failure).
    if headers.get("mcp-protocol-version").map(String::as_str) != Some("2026-07-28") {
        return Err((-32020, "missing or wrong MCP-Protocol-Version".to_string()));
    }
    if headers.get("mcp-method").map(String::as_str) != Some(rpc_method) {
        return Err((-32020, "missing or mismatched Mcp-Method".to_string()));
    }
    if rpc_method == "tools/call" {
        let expected_name = msg
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(got_header) = headers.get("mcp-name") else {
            return Err((-32020, "missing Mcp-Name header".to_string()));
        };
        let decoded = decode_rfc_base64(got_header).unwrap_or_else(|| got_header.clone());
        if decoded != expected_name {
            return Err((
                -32020,
                format!("mismatched Mcp-Name: got {decoded:?}, expected {expected_name:?}"),
            ));
        }
    }

    // Check params._meta (-32602 on failure).
    let Some(meta) = msg.pointer("/params/_meta").and_then(Value::as_object) else {
        return Err((-32602, "missing params._meta".to_string()));
    };
    if meta
        .get("io.modelcontextprotocol/protocolVersion")
        .and_then(Value::as_str)
        != Some("2026-07-28")
    {
        return Err((
            -32602,
            "missing or wrong io.modelcontextprotocol/protocolVersion".to_string(),
        ));
    }
    if !meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_some_and(Value::is_object)
    {
        return Err((
            -32602,
            "missing io.modelcontextprotocol/clientCapabilities".to_string(),
        ));
    }
    let Some(info) = meta
        .get("io.modelcontextprotocol/clientInfo")
        .and_then(Value::as_object)
    else {
        return Err((
            -32602,
            "missing io.modelcontextprotocol/clientInfo".to_string(),
        ));
    };
    if info.get("name").and_then(Value::as_str) != Some("zeal")
        || info
            .get("version")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return Err((-32602, "invalid clientInfo".to_string()));
    }

    Ok(())
}

fn decode_rfc_base64(s: &str) -> Option<String> {
    let inner = s.strip_prefix("=?base64?")?.strip_suffix("?=")?;
    let bytes = base64_decode(inner)?;
    String::from_utf8(bytes).ok()
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[allow(dead_code)]
impl FakeHttpServer {
    pub async fn start(behavior: HttpBehavior) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let url = format!("http://{addr}/mcp");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_clone = Arc::clone(&requests);
        let expired_once = Arc::new(Mutex::new(false));
        let session_counter = Arc::new(Mutex::new(0u32));

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let behavior = behavior.clone();
                let reqs = Arc::clone(&reqs_clone);
                let expired = Arc::clone(&expired_once);
                let counter = Arc::clone(&session_counter);

                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut stream);
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("/").to_string();

                    let mut headers = BTreeMap::new();
                    let mut content_length = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':') {
                            let key = k.trim().to_ascii_lowercase();
                            let val = v.trim().to_string();
                            if key == "content-length" {
                                content_length = val.parse().unwrap_or(0);
                            }
                            headers.insert(key, val);
                        }
                    }

                    let mut body_bytes = vec![0u8; content_length];
                    if content_length > 0 && reader.read_exact(&mut body_bytes).await.is_err() {
                        return;
                    }
                    let body = String::from_utf8_lossy(&body_bytes).into_owned();
                    let recorded = RecordedRequest {
                        method,
                        path,
                        headers: headers.clone(),
                        body: body.clone(),
                    };
                    if let Ok(mut guard) = reqs.lock() {
                        guard.push(recorded);
                    }

                    let msg: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let rpc_method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    let rpc_id = msg.get("id").cloned().unwrap_or(json!(1));

                    match behavior {
                        HttpBehavior::Sink => {
                            write_http(&mut stream, "200 OK", &[], "application/json", "{}").await;
                        }
                        HttpBehavior::Redirect { location } => {
                            write_http(
                                &mut stream,
                                "302 Found",
                                &[("Location", &location)],
                                "text/plain",
                                "redirecting",
                            )
                            .await;
                        }
                        HttpBehavior::Unauthorized { body: err_body } => {
                            write_http(
                                &mut stream,
                                "401 Unauthorized",
                                &[],
                                "text/plain",
                                &err_body,
                            )
                            .await;
                        }
                        HttpBehavior::EndlessSse => {
                            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(head.as_bytes()).await;
                            let chunk = format!("data: {}\n\n", "a".repeat(4096));
                            for _ in 0..5000 {
                                if stream.write_all(chunk.as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                        }
                        HttpBehavior::Custom { tools, reply } => {
                            if let Err((code, reason)) =
                                validate_stateless_headers_and_meta(&headers, &msg, rpc_method)
                            {
                                let err = json!({
                                    "jsonrpc": "2.0",
                                    "id": null,
                                    "error": { "code": code, "message": reason }
                                });
                                write_http(
                                    &mut stream,
                                    "400 Bad Request",
                                    &[],
                                    "application/json",
                                    &err.to_string(),
                                )
                                .await;
                                return;
                            }
                            let result = if rpc_method == "tools/list" {
                                json!({ "tools": tools })
                            } else {
                                json!({ "content": [{ "type": "text", "text": reply }] })
                            };
                            let resp = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": result });
                            write_http(
                                &mut stream,
                                "200 OK",
                                &[],
                                "application/json",
                                &resp.to_string(),
                            )
                            .await;
                        }
                        HttpBehavior::StatelessJson => {
                            if let Err((code, reason)) =
                                validate_stateless_headers_and_meta(&headers, &msg, rpc_method)
                            {
                                let err = json!({
                                    "jsonrpc": "2.0",
                                    "id": null,
                                    "error": { "code": code, "message": reason }
                                });
                                write_http(
                                    &mut stream,
                                    "400 Bad Request",
                                    &[],
                                    "application/json",
                                    &err.to_string(),
                                )
                                .await;
                                return;
                            }
                            let resp = stateless_response(rpc_method, &rpc_id, &msg);
                            write_http(
                                &mut stream,
                                "200 OK",
                                &[],
                                "application/json",
                                &resp.to_string(),
                            )
                            .await;
                        }
                        HttpBehavior::StatelessSse => {
                            if let Err((code, reason)) =
                                validate_stateless_headers_and_meta(&headers, &msg, rpc_method)
                            {
                                let err = json!({
                                    "jsonrpc": "2.0",
                                    "id": null,
                                    "error": { "code": code, "message": reason }
                                });
                                write_http(
                                    &mut stream,
                                    "400 Bad Request",
                                    &[],
                                    "application/json",
                                    &err.to_string(),
                                )
                                .await;
                                return;
                            }
                            let resp = stateless_response(rpc_method, &rpc_id, &msg);
                            let sse = format!(
                                "event: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
                                json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}),
                                resp
                            );
                            write_http(&mut stream, "200 OK", &[], "text/event-stream", &sse).await;
                        }
                        HttpBehavior::StatelessWithParamHeaders => {
                            if let Err((code, reason)) =
                                validate_stateless_headers_and_meta(&headers, &msg, rpc_method)
                            {
                                let err = json!({
                                    "jsonrpc": "2.0",
                                    "id": null,
                                    "error": { "code": code, "message": reason }
                                });
                                write_http(
                                    &mut stream,
                                    "400 Bad Request",
                                    &[],
                                    "application/json",
                                    &err.to_string(),
                                )
                                .await;
                                return;
                            }
                            let resp = match rpc_method {
                                "tools/list" => json!({
                                    "jsonrpc": "2.0",
                                    "id": rpc_id,
                                    "result": {
                                        "tools": [
                                            {
                                                "name": "routed_tool",
                                                "description": "Valid x-mcp-header annotations",
                                                "inputSchema": {
                                                    "type": "object",
                                                    "properties": {
                                                        "repo": { "type": "string", "x-mcp-header": "Repo" },
                                                        "num": { "type": "integer", "x-mcp-header": "Number" },
                                                        "draft": { "type": "boolean", "x-mcp-header": "Draft" }
                                                    }
                                                }
                                            },
                                            {
                                                "name": "echo café",
                                                "description": "Non-ASCII tool name",
                                                "inputSchema": { "type": "object", "properties": {} }
                                            },
                                            {
                                                "name": "bad_header_name",
                                                "description": "Invalid header name",
                                                "inputSchema": {
                                                    "type": "object",
                                                    "properties": {
                                                        "x": { "type": "string", "x-mcp-header": "Bad Header:Name" }
                                                    }
                                                }
                                            },
                                            {
                                                "name": "dup_header",
                                                "description": "Duplicate header name",
                                                "inputSchema": {
                                                    "type": "object",
                                                    "properties": {
                                                        "a": { "type": "string", "x-mcp-header": "Dup" },
                                                        "b": { "type": "string", "x-mcp-header": "dup" }
                                                    }
                                                }
                                            },
                                            {
                                                "name": "obj_header",
                                                "description": "Header on object property",
                                                "inputSchema": {
                                                    "type": "object",
                                                    "properties": {
                                                        "obj": { "type": "object", "x-mcp-header": "Obj" }
                                                    }
                                                }
                                            },
                                            {
                                                "name": "arr_header",
                                                "description": "Header on array property",
                                                "inputSchema": {
                                                    "type": "object",
                                                    "properties": {
                                                        "arr": { "type": "array", "x-mcp-header": "Arr" }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }),
                                "tools/call" => json!({
                                    "jsonrpc": "2.0",
                                    "id": rpc_id,
                                    "result": {
                                        "content": [{ "type": "text", "text": "routed-ok" }]
                                    }
                                }),
                                _ => stateless_response(rpc_method, &rpc_id, &msg),
                            };
                            write_http(
                                &mut stream,
                                "200 OK",
                                &[],
                                "application/json",
                                &resp.to_string(),
                            )
                            .await;
                        }
                        HttpBehavior::ModernError {
                            code,
                            data,
                            accept_legacy,
                        } => {
                            if accept_legacy
                                && headers.get("mcp-protocol-version").map(String::as_str)
                                    != Some("2026-07-28")
                            {
                                handle_legacy(
                                    &mut stream,
                                    rpc_method,
                                    &rpc_id,
                                    &msg,
                                    &counter,
                                    &expired,
                                    false,
                                    false,
                                )
                                .await;
                                return;
                            }
                            let mut err_obj = json!({
                                "code": code,
                                "message": format!("modern error {code}")
                            });
                            if let Some(d) = data {
                                err_obj["data"] = d;
                            }
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": null,
                                "error": err_obj
                            });
                            write_http(
                                &mut stream,
                                "400 Bad Request",
                                &[],
                                "application/json",
                                &resp.to_string(),
                            )
                            .await;
                        }
                        HttpBehavior::LegacySession {
                            expire_once,
                            jsonrpc_404,
                            jsonrpc_on_stateless_list,
                        } => {
                            if headers.get("mcp-protocol-version").map(String::as_str)
                                == Some("2026-07-28")
                                && rpc_method != "initialize"
                            {
                                if jsonrpc_on_stateless_list {
                                    let err = json!({
                                        "jsonrpc": "2.0",
                                        "id": rpc_id,
                                        "error": { "code": -32601, "message": "not initialized" }
                                    });
                                    write_http(
                                        &mut stream,
                                        "200 OK",
                                        &[],
                                        "application/json",
                                        &err.to_string(),
                                    )
                                    .await;
                                } else {
                                    write_http(
                                        &mut stream,
                                        "400 Bad Request",
                                        &[],
                                        "text/plain",
                                        "session required",
                                    )
                                    .await;
                                }
                                return;
                            }
                            handle_legacy(
                                &mut stream,
                                rpc_method,
                                &rpc_id,
                                &msg,
                                &counter,
                                &expired,
                                expire_once,
                                jsonrpc_404,
                            )
                            .await;
                        }
                    }
                });
            }
        });

        Self {
            url,
            requests,
            task,
        }
    }

    pub fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl Drop for FakeHttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_legacy(
    stream: &mut tokio::net::TcpStream,
    rpc_method: &str,
    rpc_id: &Value,
    msg: &Value,
    counter: &Arc<Mutex<u32>>,
    expired: &Arc<Mutex<bool>>,
    expire_once: bool,
    jsonrpc_404: bool,
) {
    match rpc_method {
        "initialize" => {
            let sid = {
                let mut c = counter.lock().expect("counter");
                *c += 1;
                format!("sess-{}", *c)
            };
            let resp = json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": {
                    "protocolVersion": "2025-11-25",
                    "serverInfo": { "name": "fake-http-legacy", "version": "1.0" },
                    "capabilities": { "tools": {} }
                }
            });
            write_http(
                stream,
                "200 OK",
                &[("Mcp-Session-Id", &sid)],
                "application/json",
                &resp.to_string(),
            )
            .await;
        }
        "notifications/initialized" => {
            write_http(stream, "202 Accepted", &[], "text/plain", "").await;
        }
        "tools/call" => {
            let should_expire = if expire_once {
                let mut exp = expired.lock().expect("expired");
                if !*exp {
                    *exp = true;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if should_expire {
                if jsonrpc_404 {
                    let body = json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "error": { "code": -32000, "message": "session expired" }
                    });
                    write_http(
                        stream,
                        "404 Not Found",
                        &[],
                        "application/json",
                        &body.to_string(),
                    )
                    .await;
                } else {
                    write_http(
                        stream,
                        "404 Not Found",
                        &[],
                        "text/plain",
                        "session expired",
                    )
                    .await;
                }
                return;
            }
            let resp = stateless_response(rpc_method, rpc_id, msg);
            write_http(stream, "200 OK", &[], "application/json", &resp.to_string()).await;
        }
        _ => {
            let resp = stateless_response(rpc_method, rpc_id, msg);
            write_http(stream, "200 OK", &[], "application/json", &resp.to_string()).await;
        }
    }
}

fn stateless_response(rpc_method: &str, rpc_id: &Value, msg: &Value) -> Value {
    match rpc_method {
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "tools": [{
                    "name": "http_echo",
                    "description": "Echoes over HTTP",
                    "inputSchema": {
                        "type": "object",
                        "properties": { "text": { "type": "string" } }
                    },
                    "annotations": { "readOnlyHint": true }
                }]
            }
        }),
        "tools/call" => {
            let text = msg
                .pointer("/params/arguments/text")
                .and_then(Value::as_str)
                .unwrap_or("ok");
            json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": {
                    "content": [{ "type": "text", "text": format!("http:{text}") }]
                }
            })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "error": { "code": -32601, "message": "method not found" }
        }),
    }
}

async fn write_http(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
    content_type: &str,
    body: &str,
) {
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        response.push_str(&format!("{k}: {v}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(body);
    let _ = stream.write_all(response.as_bytes()).await;
}
