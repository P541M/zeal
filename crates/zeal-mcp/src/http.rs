//! Streamable HTTP MCP transport (stateless 2026-07-28 and legacy session 2025-11-25).

use crate::clean::Cleaner;
use crate::rpc::{
    IncomingMessage, PROTOCOL_LEGACY, PROTOCOL_STATELESS, RpcError, RpcId, build_notification,
    build_request, parse_message, parse_tool_result, parse_tools_page,
};
use crate::{Limits, McpError, ServerSpec, ToolInfo, ToolResult};
use eventsource_stream::Eventsource;
use futures_util::{StreamExt, TryStreamExt};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MAX_ERROR_BODY_BYTES: usize = 2048;

#[derive(Debug, Clone)]
enum HttpMode {
    Stateless,
    Legacy {
        protocol_version: String,
        session_id: Option<String>,
    },
}

/// Active Streamable HTTP MCP client.
pub struct HttpClient {
    client: reqwest::Client,
    url: String,
    base_headers: HeaderMap,
    mode: Mutex<HttpMode>,
    next_id: AtomicI64,
    cleaner: Cleaner,
    max_message_bytes: usize,
}

enum PostOutcome {
    RpcOk(Value),
    RpcErr(RpcError),
    HttpStatus {
        status: StatusCode,
        cleaned_body: String,
    },
}

impl HttpClient {
    /// Connects to an HTTP MCP server, detects stateless vs. legacy session mode,
    /// and returns the initial tool list.
    pub async fn start(
        spec: &ServerSpec,
        resolved_headers: &BTreeMap<String, String>,
        resolved_bearer: Option<&str>,
        cleaner: Cleaner,
        limits: &Limits,
    ) -> Result<(Self, Vec<ToolInfo>), McpError> {
        let Some(url) = spec.config.url.clone() else {
            return Err(McpError::Start("missing server URL".to_string()));
        };

        let mut base_headers = HeaderMap::new();
        for (k, v) in &spec.config.headers {
            insert_header(&mut base_headers, k, v)
                .map_err(|e| McpError::Start(cleaner.clean_detail(&e)))?;
        }
        for (k, v) in resolved_headers {
            insert_header(&mut base_headers, k, v)
                .map_err(|e| McpError::Start(cleaner.clean_detail(&e)))?;
        }
        if let Some(token) = resolved_bearer {
            let val = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| McpError::Start("invalid bearer token header value".to_string()))?;
            base_headers.insert(AUTHORIZATION, val);
        }

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| McpError::Start(cleaner.clean_detail(&e.to_string())))?;

        let http = Self {
            client,
            url,
            base_headers,
            mode: Mutex::new(HttpMode::Stateless),
            next_id: AtomicI64::new(1),
            cleaner,
            max_message_bytes: limits.max_message_bytes,
        };

        let deadline = Instant::now() + limits.start_timeout;
        let tools = tokio::time::timeout(
            limits.start_timeout,
            http.detect_and_list(limits.max_tool_list_pages, deadline),
        )
        .await
        .map_err(|_| McpError::Start("HTTP MCP server startup timed out".to_string()))??;

        Ok((http, tools))
    }

    /// Calls `tools/call` with cancellation, timeout, and single 404 session recovery.
    pub async fn call_tool(
        &self,
        tool: &str,
        args: Value,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, McpError> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(McpError::Cancelled),
            res = tokio::time::timeout(timeout, self.call_tool_inner(tool, args)) => {
                match res {
                    Err(_) => Err(McpError::Timeout),
                    Ok(inner) => inner,
                }
            }
        }
    }

    async fn call_tool_inner(&self, tool: &str, args: Value) -> Result<ToolResult, McpError> {
        let params = json!({
            "name": tool,
            "arguments": args,
        });

        let mut retried_session = false;
        loop {
            let mode = self.current_mode();
            let outcome = self
                .post_rpc("tools/call", Some(tool), params.clone(), &mode)
                .await?;
            match outcome {
                PostOutcome::RpcOk(val) => return parse_tool_result(&val, &self.cleaner),
                PostOutcome::RpcErr(err) => {
                    return Err(McpError::Protocol(self.cleaner.clean_detail(&err.message)));
                }
                PostOutcome::HttpStatus {
                    status: StatusCode::NOT_FOUND,
                    cleaned_body,
                } => {
                    let has_session = matches!(
                        mode,
                        HttpMode::Legacy {
                            session_id: Some(_),
                            ..
                        }
                    );
                    if has_session && !retried_session {
                        retried_session = true;
                        self.initialize_legacy().await?;
                        continue;
                    }
                    return Err(format_http_status(StatusCode::NOT_FOUND, &cleaned_body));
                }
                PostOutcome::HttpStatus {
                    status,
                    cleaned_body,
                } => {
                    return Err(format_http_status(status, &cleaned_body));
                }
            }
        }
    }

    async fn detect_and_list(
        &self,
        max_pages: usize,
        deadline: Instant,
    ) -> Result<Vec<ToolInfo>, McpError> {
        // Attempt stateless `tools/list` first.
        let stateless_mode = HttpMode::Stateless;
        let first = self
            .post_rpc("tools/list", None, json!({}), &stateless_mode)
            .await
            .map_err(start_err)?;

        match first {
            PostOutcome::RpcOk(val) => {
                let (mut tools, mut cursor) = parse_tools_page(&val, &self.cleaner)?;
                for _ in 1..max_pages.max(1) {
                    let Some(c) = cursor else { break };
                    if Instant::now() >= deadline {
                        return Err(McpError::Start("tools/list timed out".to_string()));
                    }
                    match self
                        .post_rpc("tools/list", None, json!({ "cursor": c }), &stateless_mode)
                        .await
                        .map_err(start_err)?
                    {
                        PostOutcome::RpcOk(page_val) => {
                            let (page_tools, next) = parse_tools_page(&page_val, &self.cleaner)?;
                            tools.extend(page_tools);
                            cursor = next;
                        }
                        PostOutcome::RpcErr(err) => {
                            return Err(McpError::Start(self.cleaner.clean_detail(&err.message)));
                        }
                        PostOutcome::HttpStatus {
                            status,
                            cleaned_body,
                        } => {
                            return Err(McpError::Start(
                                format_http_status(status, &cleaned_body).to_string(),
                            ));
                        }
                    }
                }
                Ok(tools)
            }
            PostOutcome::RpcErr(err) => {
                Err(McpError::Start(self.cleaner.clean_detail(&err.message)))
            }
            PostOutcome::HttpStatus {
                status,
                cleaned_body,
            } => {
                // 4xx (other than 401/403 auth errors) without a recognised JSON-RPC error body
                // leads to legacy `initialize`.
                if status.is_client_error()
                    && status != StatusCode::UNAUTHORIZED
                    && status != StatusCode::FORBIDDEN
                {
                    self.initialize_legacy().await.map_err(start_err)?;
                    return self.list_tools_legacy(max_pages, deadline).await;
                }
                Err(McpError::Start(
                    format_http_status(status, &cleaned_body).to_string(),
                ))
            }
        }
    }

    async fn initialize_legacy(&self) -> Result<(), McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = build_request(
            id,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_LEGACY,
                "capabilities": {},
                "clientInfo": {
                    "name": "zeal",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        );

        let mut headers = self.base_headers.clone();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("mcp-protocol-version"),
            HeaderValue::from_static(PROTOCOL_LEGACY),
        );

        let resp = self
            .client
            .post(&self.url)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| McpError::Protocol(self.cleaner.clean_detail(&e.to_string())))?;

        let status = resp.status();
        let session_id = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        if !status.is_success() {
            let snippet = self.read_error_snippet(resp).await;
            return Err(format_http_status(status, &snippet));
        }

        let rpc_val = self.read_rpc_response(resp, &RpcId::Num(id)).await?;
        let negotiated = match rpc_val {
            PostOutcome::RpcOk(val) => val
                .get("protocolVersion")
                .and_then(Value::as_str)
                .map_or_else(|| PROTOCOL_LEGACY.to_string(), str::to_string),
            PostOutcome::RpcErr(err) => {
                return Err(McpError::Protocol(self.cleaner.clean_detail(&err.message)));
            }
            PostOutcome::HttpStatus {
                status,
                cleaned_body,
            } => return Err(format_http_status(status, &cleaned_body)),
        };

        let new_mode = HttpMode::Legacy {
            protocol_version: negotiated.clone(),
            session_id: session_id.clone(),
        };
        if let Ok(mut guard) = self.mode.lock() {
            *guard = new_mode.clone();
        }

        // Send notifications/initialized (202 Accepted or 200 OK).
        let mut notif_headers = self.base_headers.clone();
        notif_headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        notif_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Ok(v) = HeaderValue::from_str(&negotiated) {
            notif_headers.insert(HeaderName::from_static("mcp-protocol-version"), v);
        }
        if let Some(ref sid) = session_id
            && let Ok(v) = HeaderValue::from_str(sid)
        {
            notif_headers.insert(HeaderName::from_static("mcp-session-id"), v);
        }

        let notif = build_notification("notifications/initialized", None);
        let _ = self
            .client
            .post(&self.url)
            .headers(notif_headers)
            .json(&notif)
            .send()
            .await;

        Ok(())
    }

    async fn list_tools_legacy(
        &self,
        max_pages: usize,
        deadline: Instant,
    ) -> Result<Vec<ToolInfo>, McpError> {
        let mode = self.current_mode();
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;

        for _ in 0..max_pages.max(1) {
            if Instant::now() >= deadline {
                return Err(McpError::Start("tools/list timed out".to_string()));
            }
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            match self
                .post_rpc("tools/list", None, params, &mode)
                .await
                .map_err(start_err)?
            {
                PostOutcome::RpcOk(val) => {
                    let (page_tools, next) = parse_tools_page(&val, &self.cleaner)?;
                    tools.extend(page_tools);
                    match next {
                        Some(n) => cursor = Some(n),
                        None => break,
                    }
                }
                PostOutcome::RpcErr(err) => {
                    return Err(McpError::Start(self.cleaner.clean_detail(&err.message)));
                }
                PostOutcome::HttpStatus {
                    status,
                    cleaned_body,
                } => {
                    return Err(McpError::Start(
                        format_http_status(status, &cleaned_body).to_string(),
                    ));
                }
            }
        }
        Ok(tools)
    }

    async fn post_rpc(
        &self,
        method: &str,
        tool_name: Option<&str>,
        params: Value,
        mode: &HttpMode,
    ) -> Result<PostOutcome, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = build_request(id, method, params);

        let mut headers = self.base_headers.clone();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        match mode {
            HttpMode::Stateless => {
                headers.insert(
                    HeaderName::from_static("mcp-protocol-version"),
                    HeaderValue::from_static(PROTOCOL_STATELESS),
                );
                if let Ok(v) = HeaderValue::from_str(method) {
                    headers.insert(HeaderName::from_static("mcp-method"), v);
                }
                if let Some(name) = tool_name
                    && let Ok(v) = HeaderValue::from_str(name)
                {
                    headers.insert(HeaderName::from_static("mcp-name"), v);
                }
            }
            HttpMode::Legacy {
                protocol_version,
                session_id,
            } => {
                if let Ok(v) = HeaderValue::from_str(protocol_version) {
                    headers.insert(HeaderName::from_static("mcp-protocol-version"), v);
                }
                if let Some(sid) = session_id
                    && let Ok(v) = HeaderValue::from_str(sid)
                {
                    headers.insert(HeaderName::from_static("mcp-session-id"), v);
                }
            }
        }

        let resp = self
            .client
            .post(&self.url)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| McpError::Protocol(self.cleaner.clean_detail(&e.to_string())))?;

        let status = resp.status();
        if status.is_redirection() {
            return Err(McpError::Protocol(format!(
                "HTTP redirect ({}) is not allowed",
                status.as_u16()
            )));
        }

        if !status.is_success() {
            let raw_bytes = read_capped_bytes(resp, MAX_ERROR_BODY_BYTES).await;
            // Check if the 4xx body is a recognised JSON-RPC error object.
            if let Ok(val) = serde_json::from_slice::<Value>(&raw_bytes)
                && let Some(IncomingMessage::Response {
                    error: Some(err), ..
                }) = parse_message(val)
            {
                return Ok(PostOutcome::RpcErr(err));
            }
            let cleaned_body = self
                .cleaner
                .clean_detail(&String::from_utf8_lossy(&raw_bytes));
            return Ok(PostOutcome::HttpStatus {
                status,
                cleaned_body,
            });
        }

        self.read_rpc_response(resp, &RpcId::Num(id)).await
    }

    async fn read_rpc_response(
        &self,
        resp: reqwest::Response,
        expected_id: &RpcId,
    ) -> Result<PostOutcome, McpError> {
        let is_sse = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"));

        if is_sse {
            self.read_sse_response(resp, expected_id).await
        } else {
            self.read_json_response(resp, expected_id).await
        }
    }

    async fn read_json_response(
        &self,
        mut resp: reqwest::Response,
        expected_id: &RpcId,
    ) -> Result<PostOutcome, McpError> {
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| McpError::Protocol(self.cleaner.clean_detail(&e.to_string())))?
        {
            if buf.len().saturating_add(chunk.len()) > self.max_message_bytes {
                return Err(McpError::Protocol(
                    "HTTP response exceeded size limit (call may have run)".to_string(),
                ));
            }
            buf.extend_from_slice(&chunk);
        }

        let val: Value = serde_json::from_slice(&buf)
            .map_err(|_| McpError::Protocol("invalid JSON in HTTP MCP response".to_string()))?;

        match parse_message(val) {
            Some(IncomingMessage::Response { id, result, error }) if &id == expected_id => {
                if let Some(err) = error {
                    Ok(PostOutcome::RpcErr(err))
                } else {
                    Ok(PostOutcome::RpcOk(result.unwrap_or(Value::Null)))
                }
            }
            _ => Err(McpError::Protocol(
                "HTTP MCP response did not match request ID".to_string(),
            )),
        }
    }

    async fn read_sse_response(
        &self,
        resp: reqwest::Response,
        expected_id: &RpcId,
    ) -> Result<PostOutcome, McpError> {
        let max_bytes = self.max_message_bytes;
        let mut total_bytes = 0usize;

        let bounded_stream = resp.bytes_stream().map(move |chunk_res| {
            let chunk = chunk_res.map_err(|e| e.to_string())?;
            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > max_bytes {
                return Err("HTTP event stream exceeded size limit (call may have run)".to_string());
            }
            Ok(chunk)
        });

        let mut events = bounded_stream.eventsource();
        while let Some(ev) = events
            .try_next()
            .await
            .map_err(|e| McpError::Protocol(self.cleaner.clean_detail(&e.to_string())))?
        {
            let data = ev.data.trim();
            if data.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(IncomingMessage::Response { id, result, error }) = parse_message(val)
                && &id == expected_id
            {
                if let Some(err) = error {
                    return Ok(PostOutcome::RpcErr(err));
                }
                return Ok(PostOutcome::RpcOk(result.unwrap_or(Value::Null)));
            }
        }

        Err(McpError::Protocol(
            "HTTP event stream ended without a matching response".to_string(),
        ))
    }

    async fn read_error_snippet(&self, resp: reqwest::Response) -> String {
        let raw = read_capped_bytes(resp, MAX_ERROR_BODY_BYTES).await;
        self.cleaner.clean_detail(&String::from_utf8_lossy(&raw))
    }

    fn current_mode(&self) -> HttpMode {
        self.mode
            .lock()
            .map(|g| g.clone())
            .unwrap_or(HttpMode::Stateless)
    }
}

async fn read_capped_bytes(mut resp: reqwest::Response, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = cap.saturating_sub(out.len());
        if remaining == 0 {
            break;
        }
        let take = remaining.min(chunk.len());
        out.extend_from_slice(&chunk[..take]);
        if out.len() >= cap {
            break;
        }
    }
    out
}

fn insert_header(map: &mut HeaderMap, name: &str, value: &str) -> Result<(), String> {
    let hname = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| format!("invalid header name '{name}'"))?;
    let hval =
        HeaderValue::from_str(value).map_err(|_| format!("invalid header value for '{name}'"))?;
    map.insert(hname, hval);
    Ok(())
}

fn format_http_status(status: StatusCode, cleaned_body: &str) -> McpError {
    if cleaned_body.is_empty() {
        McpError::Protocol(format!("HTTP {}", status.as_u16()))
    } else {
        McpError::Protocol(format!("HTTP {}: {cleaned_body}", status.as_u16()))
    }
}

fn start_err(err: McpError) -> McpError {
    match err {
        McpError::Start(s) => McpError::Start(s),
        other => McpError::Start(other.to_string()),
    }
}
