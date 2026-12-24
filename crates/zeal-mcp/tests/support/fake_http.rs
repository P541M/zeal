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
    /// Modern stateless server (2026-07-28), responds with JSON.
    StatelessJson,
    /// Modern stateless server responding with `text/event-stream`.
    StatelessSse,
    /// Legacy server requiring `initialize` + `Mcp-Session-Id`.
    /// If `expire_once` is true, returns 404 on the first `tools/call` to test session re-init.
    LegacySession { expire_once: bool },
    /// Streams an endless SSE body without finishing.
    EndlessSse,
    /// Returns 302 redirect to `location`.
    Redirect { location: String },
    /// Returns 401 with a body containing the given text.
    Unauthorized { body: String },
    /// Records requests and returns 200 OK empty JSON (e.g. redirect target check).
    Sink,
}

#[allow(dead_code)]
pub struct FakeHttpServer {
    pub url: String,
    pub requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: JoinHandle<()>,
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
                        HttpBehavior::StatelessJson => {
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
                            let resp = stateless_response(rpc_method, &rpc_id, &msg);
                            let sse = format!(
                                "event: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
                                json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}),
                                resp
                            );
                            write_http(&mut stream, "200 OK", &[], "text/event-stream", &sse).await;
                        }
                        HttpBehavior::LegacySession { expire_once } => {
                            // Reject stateless 2026-07-28 requests without initialize.
                            if headers.get("mcp-protocol-version").map(String::as_str)
                                == Some("2026-07-28")
                                && rpc_method != "initialize"
                            {
                                write_http(
                                    &mut stream,
                                    "400 Bad Request",
                                    &[],
                                    "text/plain",
                                    "session required",
                                )
                                .await;
                                return;
                            }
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
                                        &mut stream,
                                        "200 OK",
                                        &[("Mcp-Session-Id", &sid)],
                                        "application/json",
                                        &resp.to_string(),
                                    )
                                    .await;
                                }
                                "notifications/initialized" => {
                                    write_http(&mut stream, "202 Accepted", &[], "text/plain", "")
                                        .await;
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
                                        write_http(
                                            &mut stream,
                                            "404 Not Found",
                                            &[],
                                            "text/plain",
                                            "session expired",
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
                                _ => {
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
                            }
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
