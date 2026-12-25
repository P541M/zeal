//! JSON-RPC 2.0 wire types, bounded line reading, and MCP payload parsers.

use crate::clean::Cleaner;
use crate::{McpError, ToolInfo, ToolResult};
use reqwest::header::HeaderName;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Stateless MCP protocol version (2026-07-28).
pub const PROTOCOL_STATELESS: &str = "2026-07-28";
/// Legacy session-based MCP protocol version (2025-11-25).
pub const PROTOCOL_LEGACY: &str = "2025-11-25";

/// Older MCP protocol versions supported via the `initialize` handshake.
pub const LEGACY_SUPPORTED_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

/// JSON-RPC method-not-found error code returned for unsupported server requests.
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;

/// Modern stateless MCP error codes (2026-07-28).
pub const ERR_MODERN_HEADER: i64 = -32020;
pub const ERR_MODERN_21: i64 = -32021;
pub const ERR_UNSUPPORTED_VERSION: i64 = -32022;

/// Maximum prefix bytes retained from an oversized line to attempt ID extraction.
const OVERSIZED_PREFIX_BYTES: usize = 512;

/// JSON-RPC request/response identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcId {
    Num(i64),
    Str(String),
}

/// JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default)]
    pub data: Option<Value>,
}

/// Parsed incoming JSON-RPC message.
#[derive(Debug, Clone)]
pub enum IncomingMessage {
    Response {
        id: RpcId,
        result: Option<Value>,
        error: Option<RpcError>,
    },
    Request {
        id: RpcId,
        method: String,
        #[allow(dead_code)]
        params: Option<Value>,
    },
    Notification {
        #[allow(dead_code)]
        method: String,
        #[allow(dead_code)]
        params: Option<Value>,
    },
}

/// Result of reading one `\n`-delimited line with a strict byte bound enforced while reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineRead {
    Eof,
    Line(Vec<u8>),
    Oversized { prefix: Vec<u8> },
}

/// Outcome of negotiating protocol version from `supportedVersions` or `-32022` `data.supported`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionDecision {
    Stateless,
    Legacy(String),
    Unsupported(Vec<String>),
}

/// Reads a single `\n`-delimited line from `reader`, enforcing `max_bytes` **while reading**.
pub async fn read_bounded_line<R>(reader: &mut R, max_bytes: usize) -> io::Result<LineRead>
where
    R: AsyncBufRead + Unpin,
{
    let mut buf = Vec::new();
    let mut oversized = false;
    let mut prefix = Vec::new();
    let mut saw_any = false;

    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if !saw_any {
                return Ok(LineRead::Eof);
            }
            if oversized {
                return Ok(LineRead::Oversized { prefix });
            }
            trim_trailing_cr(&mut buf);
            return Ok(LineRead::Line(buf));
        }
        saw_any = true;

        let newline_pos = chunk.iter().position(|&b| b == b'\n');
        let slice = match newline_pos {
            Some(pos) => &chunk[..pos],
            None => chunk,
        };
        let consume_len = match newline_pos {
            Some(pos) => pos + 1,
            None => chunk.len(),
        };

        if !oversized {
            if buf.len().saturating_add(slice.len()) > max_bytes {
                oversized = true;
                let keep = buf.len().min(OVERSIZED_PREFIX_BYTES);
                prefix.extend_from_slice(&buf[..keep]);
                if prefix.len() < OVERSIZED_PREFIX_BYTES {
                    let need = (OVERSIZED_PREFIX_BYTES - prefix.len()).min(slice.len());
                    prefix.extend_from_slice(&slice[..need]);
                }
                buf.clear();
                buf.shrink_to_fit();
            } else {
                buf.extend_from_slice(slice);
            }
        }

        reader.consume(consume_len);

        if newline_pos.is_some() {
            if oversized {
                return Ok(LineRead::Oversized { prefix });
            }
            trim_trailing_cr(&mut buf);
            return Ok(LineRead::Line(buf));
        }
    }
}

fn trim_trailing_cr(buf: &mut Vec<u8>) {
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
}

/// Best-effort extraction of `"id": <num|str>` from a truncated JSON prefix.
#[must_use]
pub fn extract_id_from_prefix(prefix: &[u8]) -> Option<RpcId> {
    let text = std::str::from_utf8(prefix).ok()?;
    let idx = text.find("\"id\"")?;
    let rest = text[idx + 4..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if let Some(after_quote) = rest.strip_prefix('"') {
        let end = after_quote.find('"')?;
        return Some(RpcId::Str(after_quote[..end].to_string()));
    }
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse::<i64>().ok().map(RpcId::Num)
}

/// Longest text used as an ID. An answer repeats it, so a long one would cost memory.
const MAX_ID_BYTES: usize = 256;

/// Parses a JSON value into an [`IncomingMessage`].
pub fn parse_message(value: Value) -> Option<IncomingMessage> {
    let obj = value.as_object()?;
    if let Some(Value::String(id)) = obj.get("id")
        && id.len() > MAX_ID_BYTES
    {
        return None;
    }
    let id = obj
        .get("id")
        .and_then(|v| serde_json::from_value::<RpcId>(v.clone()).ok());
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string);

    match (id, method) {
        (Some(id), Some(method)) => Some(IncomingMessage::Request {
            id,
            method,
            params: obj.get("params").cloned(),
        }),
        (None, Some(method)) => Some(IncomingMessage::Notification {
            method,
            params: obj.get("params").cloned(),
        }),
        (Some(id), None) => {
            let result = obj.get("result").cloned();
            let error = obj
                .get("error")
                .and_then(|e| serde_json::from_value::<RpcError>(e.clone()).ok());
            if result.is_some() || error.is_some() {
                Some(IncomingMessage::Response { id, result, error })
            } else {
                None
            }
        }
        (None, None) => None,
    }
}

/// Extracts a JSON-RPC `error` object from a JSON payload even when `id` is `null` or omitted.
#[must_use]
pub fn parse_jsonrpc_error(value: &Value) -> Option<RpcError> {
    let obj = value.as_object()?;
    let err_val = obj.get("error")?;
    serde_json::from_value::<RpcError>(err_val.clone()).ok()
}

/// Builds the `_meta` object required on every stateless 2026-07-28 request.
#[must_use]
pub fn stateless_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL_STATELESS,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {
            "name": "zeal",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

/// Attaches stateless `_meta` to a request `params` object.
#[must_use]
pub fn with_stateless_meta(mut params: Value) -> Value {
    let meta = stateless_meta();
    match &mut params {
        Value::Object(map) => {
            map.insert("_meta".to_string(), meta);
            params
        }
        _ => json!({ "_meta": meta }),
    }
}

/// Decides which protocol mode to use given a server's advertised supported versions.
///
/// - If `supported` is `None` (missing in `server/discover` result) or contains `2026-07-28`: `Stateless`.
/// - Otherwise if any version in [`LEGACY_SUPPORTED_VERSIONS`] is present: `Legacy`.
/// - Otherwise: `Unsupported`.
#[must_use]
pub fn decide_version(supported: Option<&[String]>) -> VersionDecision {
    let Some(versions) = supported else {
        return VersionDecision::Stateless;
    };
    if versions.iter().any(|v| v == PROTOCOL_STATELESS) {
        return VersionDecision::Stateless;
    }
    for &legacy in LEGACY_SUPPORTED_VERSIONS {
        if versions.iter().any(|v| v == legacy) {
            return VersionDecision::Legacy(legacy.to_string());
        }
    }
    VersionDecision::Unsupported(versions.to_vec())
}

/// Extracts string list from a `server/discover` result's `supportedVersions`.
#[must_use]
pub fn extract_discover_versions(result: &Value) -> Option<Vec<String>> {
    let arr = result.get("supportedVersions")?.as_array()?;
    Some(
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    )
}

/// Extracts string list from a `-32022` error's `data.supported`.
#[must_use]
pub fn extract_error_supported_versions(err: &RpcError) -> Vec<String> {
    err.data
        .as_ref()
        .and_then(|d| d.get("supported"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Formats a start error naming unsupported versions.
#[must_use]
pub fn format_unsupported_versions(versions: &[String], cleaner: &Cleaner) -> McpError {
    let list = if versions.is_empty() {
        "none".to_string()
    } else {
        cleaner.clean_detail(&versions.join(", "))
    };
    McpError::Start(format!(
        "MCP server supports incompatible protocol versions: {list}"
    ))
}

/// Builds a JSON-RPC 2.0 request object.
#[must_use]
pub fn build_request(id: i64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Builds a JSON-RPC 2.0 notification object.
#[must_use]
pub fn build_notification(method: &str, params: Option<Value>) -> Value {
    match params {
        Some(p) => json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": p,
        }),
        None => json!({
            "jsonrpc": "2.0",
            "method": method,
        }),
    }
}

/// Builds a JSON-RPC 2.0 success response.
#[must_use]
pub fn build_result_response(id: &RpcId, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// Builds a JSON-RPC 2.0 error response.
#[must_use]
pub fn build_error_response(id: &RpcId, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

/// One validated `x-mcp-header` mapping extracted from a raw tool `inputSchema`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamHeaderSpec {
    pub path: Vec<String>,
    pub header_name: String,
}

/// Parsed page of `tools/list`.
pub struct ToolsPage {
    pub tools: Vec<ToolInfo>,
    pub param_headers: HashMap<String, Vec<ParamHeaderSpec>>,
    pub next_cursor: Option<String>,
    /// Tools that can't be offered: an unusable name or an invalid header annotation.
    pub left_out: usize,
}

/// Checks `resultType` on `tools/list` or `tools/call`: anything other than `"complete"`
/// or missing is rejected.
pub fn check_result_type(result: &Value, cleaner: &Cleaner) -> Result<(), McpError> {
    if let Some(rt_val) = result.get("resultType")
        && !rt_val.is_null()
    {
        match rt_val.as_str() {
            Some("complete") => {}
            Some(other) => {
                return Err(McpError::Rejected(format!(
                    "unsupported resultType '{}'",
                    cleaner.clean_detail(other)
                )));
            }
            None => {
                return Err(McpError::Rejected(
                    "invalid non-string resultType".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Parses one page of a `tools/list` result.
///
/// - Rejects any `resultType` other than `"complete"` or missing.
/// - Drops any tool whose name changes when cleaned.
/// - When `extract_http_headers` is true, validates `x-mcp-header` annotations on raw
///   `inputSchema` properties and drops any tool with an invalid annotation.
pub fn parse_tools_page(
    result: &Value,
    cleaner: &Cleaner,
    extract_http_headers: bool,
) -> Result<ToolsPage, McpError> {
    check_result_type(result, cleaner)?;

    let Some(tools_val) = result.get("tools").and_then(Value::as_array) else {
        return Err(McpError::Protocol(
            "tools/list response missing 'tools' array".to_string(),
        ));
    };

    let mut tools = Vec::with_capacity(tools_val.len());
    let mut param_headers = HashMap::new();
    let mut left_out = 0;

    for item in tools_val {
        let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
            left_out += 1;
            continue;
        };
        let cleaned_name = cleaner.clean_tool_name(raw_name);
        // Leave out any tool whose name is empty or changes when cleaned.
        if cleaned_name.is_empty() || cleaned_name != raw_name {
            left_out += 1;
            continue;
        }

        let raw_schema = item.get("inputSchema");
        if extract_http_headers && let Some(schema_val) = raw_schema {
            match extract_param_headers(schema_val) {
                Ok(specs) => {
                    if !specs.is_empty() {
                        param_headers.insert(cleaned_name.clone(), specs);
                    }
                }
                Err(()) => {
                    // Invalid x-mcp-header annotation -> leave out the tool.
                    left_out += 1;
                    continue;
                }
            }
        }

        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(|d| cleaner.clean_description(d))
            .unwrap_or_default();
        let input_schema = raw_schema
            .map(|s| cleaner.reduce_schema(s))
            .unwrap_or_else(crate::clean::empty_object_schema);

        let annotations = item.get("annotations").and_then(Value::as_object);
        let destructive = annotations
            .and_then(|a| a.get("destructiveHint"))
            .and_then(Value::as_bool)
            == Some(true);
        let not_read_only = annotations
            .and_then(|a| a.get("readOnlyHint"))
            .and_then(Value::as_bool)
            == Some(false);
        let declared_write = destructive || not_read_only;

        tools.push(ToolInfo {
            name: cleaned_name,
            description,
            input_schema,
            declared_write,
        });
    }

    let next_cursor = result
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_string);

    Ok(ToolsPage {
        tools,
        param_headers,
        next_cursor,
        left_out,
    })
}

/// Walks `properties` of a raw JSON Schema to extract and validate `"x-mcp-header"` annotations.
/// Returns `Err(())` if any annotation is invalid (not a valid header name, duplicate, or on an
/// object/array property).
fn extract_param_headers(schema: &Value) -> Result<Vec<ParamHeaderSpec>, ()> {
    let Some(root_obj) = schema.as_object() else {
        return Ok(Vec::new());
    };
    let mut specs = Vec::new();
    let mut seen_headers = HashSet::new();
    let mut path = Vec::new();
    walk_properties(root_obj, &mut path, &mut seen_headers, &mut specs, 0)?;
    Ok(specs)
}

fn walk_properties(
    obj: &Map<String, Value>,
    path: &mut Vec<String>,
    seen_headers: &mut HashSet<String>,
    specs: &mut Vec<ParamHeaderSpec>,
    depth: usize,
) -> Result<(), ()> {
    if depth >= 8 {
        return Ok(());
    }
    let Some(props) = obj.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };
    for (prop_name, prop_val) in props {
        let Some(prop_obj) = prop_val.as_object() else {
            continue;
        };
        path.push(prop_name.clone());

        if let Some(hdr_val) = prop_obj.get("x-mcp-header") {
            let Some(hdr_str) = hdr_val.as_str() else {
                return Err(());
            };
            if !is_valid_param_header_suffix(hdr_str) {
                return Err(());
            }
            if is_object_or_array_property(prop_obj) {
                return Err(());
            }
            let lower = hdr_str.to_ascii_lowercase();
            if !seen_headers.insert(lower) {
                return Err(());
            }
            specs.push(ParamHeaderSpec {
                path: path.clone(),
                header_name: hdr_str.to_string(),
            });
        }

        walk_properties(prop_obj, path, seen_headers, specs, depth + 1)?;
        path.pop();
    }
    Ok(())
}

fn is_valid_param_header_suffix(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let full = format!("mcp-param-{name}");
    HeaderName::from_bytes(name.as_bytes()).is_ok()
        && HeaderName::from_bytes(full.as_bytes()).is_ok()
}

fn is_object_or_array_property(prop_obj: &Map<String, Value>) -> bool {
    if prop_obj.contains_key("properties") || prop_obj.contains_key("items") {
        return true;
    }
    match prop_obj.get("type") {
        Some(Value::String(t)) => t == "object" || t == "array",
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .any(|t| t == "object" || t == "array"),
        _ => false,
    }
}

/// Parses a `tools/call` result payload into a [`ToolResult`], cleaning all output.
pub fn parse_tool_result(result: &Value, cleaner: &Cleaner) -> Result<ToolResult, McpError> {
    check_result_type(result, cleaner)?;

    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for item in content {
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if kind == "text" {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                }
            } else {
                parts.push(format!("[non-text content: {kind}]"));
            }
        }
    }

    let joined = parts.join("\n");
    let text = cleaner.clean_result(&joined);
    Ok(ToolResult { text, is_error })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn bounded_line_enforces_limit_while_reading_and_stays_synced() {
        let data = b"{\"id\":1}\n{\"id\":2,\"pad\":\"aaaaaaaaaaaaaaaaaaaa\"}\n{\"id\":3}\n";
        let mut reader = BufReader::with_capacity(8, &data[..]);

        assert_eq!(
            read_bounded_line(&mut reader, 16).await.expect("line 1"),
            LineRead::Line(b"{\"id\":1}".to_vec())
        );

        let line2 = read_bounded_line(&mut reader, 16).await.expect("line 2");
        match line2 {
            LineRead::Oversized { prefix } => {
                assert_eq!(extract_id_from_prefix(&prefix), Some(RpcId::Num(2)));
            }
            other => panic!("expected Oversized, got {other:?}"),
        }

        assert_eq!(
            read_bounded_line(&mut reader, 16).await.expect("line 3"),
            LineRead::Line(b"{\"id\":3}".to_vec())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 16).await.expect("eof"),
            LineRead::Eof
        );
    }

    #[test]
    fn a_request_with_a_huge_id_is_not_answered() {
        let request = |id: &str| json!({ "jsonrpc": "2.0", "id": id, "method": "ping" });
        assert!(parse_message(request("abc")).is_some());
        assert!(parse_message(request(&"x".repeat(1_000))).is_none());
    }

    #[test]
    fn parse_tool_result_handles_non_text_and_non_complete_result_types() {
        let cleaner = Cleaner::default();
        let res = parse_tool_result(
            &json!({
                "content": [
                    { "type": "text", "text": "hello" },
                    { "type": "image", "data": "AAAA" }
                ]
            }),
            &cleaner,
        )
        .expect("ok");
        assert_eq!(res.text, "hello\n[non-text content: image]");
        assert!(!res.is_error);

        for rt in ["input_required", "pending", "deferred"] {
            let err = parse_tool_result(&json!({ "resultType": rt, "content": [] }), &cleaner)
                .expect_err("non-complete resultType must be rejected");
            assert!(matches!(err, McpError::Rejected(_)));
        }
    }
}
