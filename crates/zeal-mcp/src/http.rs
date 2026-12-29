//! Streamable HTTP MCP transport (stateless 2026-07-28 and legacy session 2025-11-25).

use crate::clean::Cleaner;
use crate::rpc::{
    ERR_MODERN_21, ERR_MODERN_HEADER, ERR_UNSUPPORTED_VERSION, IncomingMessage, PROTOCOL_LEGACY,
    PROTOCOL_STATELESS, ParamHeaderSpec, RpcError, RpcId, VersionDecision, build_notification,
    build_request, decide_version, extract_error_supported_versions, format_unsupported_versions,
    parse_jsonrpc_error, parse_message, parse_tool_result, parse_tools_page, with_stateless_meta,
};
use crate::{Limits, McpError, ServerSpec, ToolInfo, ToolResult};
use eventsource_stream::Eventsource;
use futures_util::{StreamExt, TryStreamExt};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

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
    param_headers: Mutex<HashMap<String, Vec<ParamHeaderSpec>>>,
    next_id: AtomicI64,
    left_out: AtomicUsize,
    cleaner: Cleaner,
    max_message_bytes: usize,
}

enum PostOutcome {
    RpcOk(Value),
    RpcErr {
        status: StatusCode,
        error: RpcError,
    },
    HttpStatus {
        status: StatusCode,
        cleaned_body: String,
    },
}

/// Encodes a header value for `Mcp-Name` and `Mcp-Param-*` per MCP 2026-07-28:
/// if the value contains any non-printable-ASCII char, has leading or trailing spaces,
/// or itself looks like `=?base64?...?=`, encodes UTF-8 bytes as `=?base64?<b64>?=`.
#[must_use]
pub fn encode_mcp_header_value(value: &str) -> String {
    let needs_encoding = value.starts_with(' ')
        || value.ends_with(' ')
        || looks_like_base64_word(value)
        || value.bytes().any(|b| !(0x20..=0x7E).contains(&b));

    if needs_encoding {
        format!("=?base64?{}?=", base64_encode(value.as_bytes()))
    } else {
        value.to_string()
    }
}

fn looks_like_base64_word(s: &str) -> bool {
    s.len() >= 11
        && s.get(..9)
            .is_some_and(|start| start.eq_ignore_ascii_case("=?base64?"))
        && s.ends_with("?=")
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Returns true if `raw_url` points to a loopback host (`localhost`, `127.0.0.0/8`, `::1`).
#[must_use]
pub fn is_loopback_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    match parsed.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

impl HttpClient {
    /// Number of listed tools that can't be offered.
    #[must_use]
    pub fn left_out(&self) -> usize {
        self.left_out.load(Ordering::SeqCst)
    }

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

        let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        if is_loopback_url(&url) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| McpError::Start(cleaner.clean_detail(&e.without_url().to_string())))?;

        let http = Self {
            client,
            url,
            base_headers,
            mode: Mutex::new(HttpMode::Stateless),
            param_headers: Mutex::new(HashMap::new()),
            left_out: AtomicUsize::new(0),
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
            let extra_param_headers = if matches!(mode, HttpMode::Stateless) {
                self.build_param_headers(tool, &params["arguments"])
            } else {
                Vec::new()
            };

            let outcome = self
                .post_rpc(
                    "tools/call",
                    Some(tool),
                    params.clone(),
                    &mode,
                    &extra_param_headers,
                )
                .await?;
            match outcome {
                PostOutcome::RpcOk(val) => return parse_tool_result(&val, &self.cleaner),
                PostOutcome::RpcErr {
                    status: StatusCode::NOT_FOUND,
                    error,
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
                        self.initialize_legacy(PROTOCOL_LEGACY).await?;
                        continue;
                    }
                    return Err(McpError::Protocol(
                        self.cleaner.clean_detail(&error.message),
                    ));
                }
                PostOutcome::RpcErr { error, .. } => {
                    return Err(McpError::Protocol(
                        self.cleaner.clean_detail(&error.message),
                    ));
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
                        self.initialize_legacy(PROTOCOL_LEGACY).await?;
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

    fn build_param_headers(&self, tool: &str, args: &Value) -> Vec<(String, String)> {
        let specs = self
            .param_headers
            .lock()
            .ok()
            .and_then(|map| map.get(tool).cloned())
            .unwrap_or_default();

        let mut out = Vec::new();
        for spec in specs {
            let Some(val) = lookup_arg_path(args, &spec.path) else {
                continue;
            };
            let formatted = match val {
                Value::String(s) => encode_mcp_header_value(s),
                Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
                Value::Bool(b) => {
                    if *b {
                        "true".to_string()
                    } else {
                        "false".to_string()
                    }
                }
                _ => continue,
            };
            out.push((format!("Mcp-Param-{}", spec.header_name), formatted));
        }
        out
    }

    async fn detect_and_list(
        &self,
        max_pages: usize,
        deadline: Instant,
    ) -> Result<Vec<ToolInfo>, McpError> {
        let stateless_mode = HttpMode::Stateless;
        let first = self
            .post_rpc("tools/list", None, json!({}), &stateless_mode, &[])
            .await
            .map_err(start_err)?;

        match first {
            PostOutcome::RpcOk(val) => {
                let page = parse_tools_page(&val, &self.cleaner, true)?;
                let mut tools = page.tools;
                self.left_out.fetch_add(page.left_out, Ordering::SeqCst);
                let mut all_param_headers = page.param_headers;
                let mut cursor = page.next_cursor;

                for _ in 1..max_pages.max(1) {
                    let Some(c) = cursor else { break };
                    if Instant::now() >= deadline {
                        return Err(McpError::Start("tools/list timed out".to_string()));
                    }
                    match self
                        .post_rpc(
                            "tools/list",
                            None,
                            json!({ "cursor": c }),
                            &stateless_mode,
                            &[],
                        )
                        .await
                        .map_err(start_err)?
                    {
                        PostOutcome::RpcOk(page_val) => {
                            let next_page = parse_tools_page(&page_val, &self.cleaner, true)?;
                            tools.extend(next_page.tools);
                            self.left_out
                                .fetch_add(next_page.left_out, Ordering::SeqCst);
                            all_param_headers.extend(next_page.param_headers);
                            cursor = next_page.next_cursor;
                        }
                        PostOutcome::RpcErr { error, .. } => {
                            return Err(McpError::Start(self.cleaner.clean_detail(&error.message)));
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

                if let Ok(mut guard) = self.param_headers.lock() {
                    *guard = all_param_headers;
                }
                Ok(tools)
            }
            PostOutcome::RpcErr { status, error } => {
                if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                    return Err(McpError::Start(
                        format_http_status(status, &self.cleaner.clean_detail(&error.message))
                            .to_string(),
                    ));
                }
                match error.code {
                    ERR_UNSUPPORTED_VERSION => {
                        let supported = extract_error_supported_versions(&error);
                        match decide_version(Some(&supported)) {
                            VersionDecision::Legacy(ver) => {
                                self.initialize_legacy(&ver).await.map_err(start_err)?;
                                self.list_tools_legacy(max_pages, deadline).await
                            }
                            VersionDecision::Unsupported(versions) => {
                                Err(format_unsupported_versions(&versions, &self.cleaner))
                            }
                            VersionDecision::Stateless => {
                                Err(McpError::Start(self.cleaner.clean_detail(&error.message)))
                            }
                        }
                    }
                    ERR_MODERN_HEADER | ERR_MODERN_21 => {
                        // Modern server rejected request headers/framing; do not fall back.
                        Err(McpError::Start(self.cleaner.clean_detail(&error.message)))
                    }
                    _ => {
                        // Any other JSON-RPC error on the first tools/list leads to legacy initialize.
                        self.initialize_legacy(PROTOCOL_LEGACY)
                            .await
                            .map_err(start_err)?;
                        self.list_tools_legacy(max_pages, deadline).await
                    }
                }
            }
            PostOutcome::HttpStatus {
                status,
                cleaned_body,
            } => {
                if status.is_client_error()
                    && status != StatusCode::UNAUTHORIZED
                    && status != StatusCode::FORBIDDEN
                {
                    self.initialize_legacy(PROTOCOL_LEGACY)
                        .await
                        .map_err(start_err)?;
                    return self.list_tools_legacy(max_pages, deadline).await;
                }
                Err(McpError::Start(
                    format_http_status(status, &cleaned_body).to_string(),
                ))
            }
        }
    }

    async fn initialize_legacy(&self, protocol_version: &str) -> Result<(), McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = build_request(
            id,
            "initialize",
            json!({
                "protocolVersion": protocol_version,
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
        if let Ok(v) = HeaderValue::from_str(protocol_version) {
            headers.insert(HeaderName::from_static("mcp-protocol-version"), v);
        }

        let resp = self
            .client
            .post(&self.url)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                McpError::Protocol(self.cleaner.clean_detail(&e.without_url().to_string()))
            })?;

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
                .map_or_else(|| protocol_version.to_string(), str::to_string),
            PostOutcome::RpcErr { error, .. } => {
                return Err(McpError::Protocol(
                    self.cleaner.clean_detail(&error.message),
                ));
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
            *guard = new_mode;
        }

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
                .post_rpc("tools/list", None, params, &mode, &[])
                .await
                .map_err(start_err)?
            {
                PostOutcome::RpcOk(val) => {
                    let page = parse_tools_page(&val, &self.cleaner, false)?;
                    tools.extend(page.tools);
                    self.left_out.fetch_add(page.left_out, Ordering::SeqCst);
                    match page.next_cursor {
                        Some(n) => cursor = Some(n),
                        None => break,
                    }
                }
                PostOutcome::RpcErr { error, .. } => {
                    return Err(McpError::Start(self.cleaner.clean_detail(&error.message)));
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
        extra_headers: &[(String, String)],
    ) -> Result<PostOutcome, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body_params = match mode {
            HttpMode::Stateless => with_stateless_meta(params),
            HttpMode::Legacy { .. } => params,
        };
        let body = build_request(id, method, body_params);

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
                if let Some(name) = tool_name {
                    let encoded = encode_mcp_header_value(name);
                    if let Ok(v) = HeaderValue::from_str(&encoded) {
                        headers.insert(HeaderName::from_static("mcp-name"), v);
                    }
                }
                for (k, v) in extra_headers {
                    let _ = insert_header(&mut headers, k, v);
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
            .map_err(|e| {
                McpError::Protocol(self.cleaner.clean_detail(&e.without_url().to_string()))
            })?;

        let status = resp.status();
        if status.is_redirection() {
            return Err(McpError::Protocol(format!(
                "HTTP redirect ({}) is not allowed",
                status.as_u16()
            )));
        }

        if !status.is_success() {
            let retry_after = (status == StatusCode::TOO_MANY_REQUESTS)
                .then(|| {
                    resp.headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.trim().parse::<u64>().ok())
                })
                .flatten();
            let raw_bytes = read_capped_bytes(resp, MAX_ERROR_BODY_BYTES).await;
            if let Ok(val) = serde_json::from_slice::<Value>(&raw_bytes)
                && let Some(error) = parse_jsonrpc_error(&val)
            {
                return Ok(PostOutcome::RpcErr { status, error });
            }
            let mut cleaned_body = self
                .cleaner
                .clean_detail(&String::from_utf8_lossy(&raw_bytes));
            if let Some(secs) = retry_after {
                cleaned_body = if cleaned_body.is_empty() {
                    format!("retry-after: {secs}")
                } else {
                    format!("retry-after: {secs}; {cleaned_body}")
                };
            }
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
        let status = resp.status();
        let is_sse = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"));

        if is_sse {
            self.read_sse_response(resp, status, expected_id).await
        } else {
            self.read_json_response(resp, status, expected_id).await
        }
    }

    async fn read_json_response(
        &self,
        mut resp: reqwest::Response,
        status: StatusCode,
        expected_id: &RpcId,
    ) -> Result<PostOutcome, McpError> {
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            McpError::Protocol(self.cleaner.clean_detail(&e.without_url().to_string()))
        })? {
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
                    Ok(PostOutcome::RpcErr { status, error: err })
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
        status: StatusCode,
        expected_id: &RpcId,
    ) -> Result<PostOutcome, McpError> {
        let max_bytes = self.max_message_bytes;
        let mut total_bytes = 0usize;

        let bounded_stream = resp.bytes_stream().map(move |chunk_res| {
            let chunk = chunk_res.map_err(|e| e.without_url().to_string())?;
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
                    return Ok(PostOutcome::RpcErr { status, error: err });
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

fn lookup_arg_path<'a>(args: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = args;
    for segment in path {
        cur = cur.as_object()?.get(segment)?;
    }
    Some(cur)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_mcp_header_value_handles_ascii_spaces_unicode_and_base64_prefix() {
        assert_eq!(encode_mcp_header_value("echo"), "echo");
        assert_eq!(encode_mcp_header_value("a b"), "a b");
        // The ninth byte falls inside a character.
        assert_eq!(
            encode_mcp_header_value("=?base64é?="),
            "=?base64?PT9iYXNlNjTDqT89?="
        );
        assert_eq!(encode_mcp_header_value(" lead"), "=?base64?IGxlYWQ=?=");
        assert_eq!(encode_mcp_header_value("trail "), "=?base64?dHJhaWwg?=");
        assert_eq!(encode_mcp_header_value("café"), "=?base64?Y2Fmw6k=?=");
        assert_eq!(
            encode_mcp_header_value("=?base64?abc?="),
            "=?base64?PT9iYXNlNjQ/YWJjPz0=?="
        );
    }

    #[test]
    fn is_loopback_url_detects_loopback_hosts() {
        assert!(is_loopback_url("http://127.0.0.1:8080/mcp"));
        assert!(is_loopback_url("http://localhost:3000/mcp"));
        assert!(is_loopback_url("http://[::1]:8080/mcp"));
        assert!(!is_loopback_url("https://api.githubcopilot.com/mcp/"));
    }
}
