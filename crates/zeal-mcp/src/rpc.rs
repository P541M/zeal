//! JSON-RPC 2.0 wire types, bounded line reading, and MCP payload parsers.

use crate::clean::Cleaner;
use crate::{McpError, ToolInfo, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Stateless MCP protocol version (2026-07-28).
pub const PROTOCOL_STATELESS: &str = "2026-07-28";
/// Legacy session-based MCP protocol version (2025-11-25).
pub const PROTOCOL_LEGACY: &str = "2025-11-25";

/// JSON-RPC method-not-found error code returned for unsupported server requests.
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;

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

/// Reads a single `\n`-delimited line from `reader`, enforcing `max_bytes` **while reading**.
///
/// If a line exceeds `max_bytes`, this function stops buffering and drains the remaining bytes
/// until the next `\n` or EOF so subsequent lines remain synchronized, without ever allocating
/// more than `max_bytes`.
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

/// Parses a JSON value into an [`IncomingMessage`].
pub fn parse_message(value: Value) -> Option<IncomingMessage> {
    let obj = value.as_object()?;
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

/// Returns true if a `server/discover` error indicates a stateless server that rejected
/// the proposed protocol version (still a modern stateless server).
#[must_use]
pub fn is_unsupported_version_error(err: &RpcError) -> bool {
    let lower = err.message.to_ascii_lowercase();
    lower.contains("unsupported") && lower.contains("version") || lower.contains("protocol version")
}

/// Parses one page of a `tools/list` result, returning `(tools, next_cursor)`.
pub fn parse_tools_page(
    result: &Value,
    cleaner: &Cleaner,
) -> Result<(Vec<ToolInfo>, Option<String>), McpError> {
    let Some(tools_val) = result.get("tools").and_then(Value::as_array) else {
        return Err(McpError::Protocol(
            "tools/list response missing 'tools' array".to_string(),
        ));
    };

    let mut tools = Vec::with_capacity(tools_val.len());
    for item in tools_val {
        let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = cleaner.clean_tool_name(raw_name);
        if name.is_empty() {
            continue;
        }
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(|d| cleaner.clean_description(d))
            .unwrap_or_default();
        let input_schema = item
            .get("inputSchema")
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
            name,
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

    Ok((tools, next_cursor))
}

/// Parses a `tools/call` result payload into a [`ToolResult`], cleaning all output.
pub fn parse_tool_result(result: &Value, cleaner: &Cleaner) -> Result<ToolResult, McpError> {
    // Stateless 2026-07-28 resultType check: missing counts as "complete"; "input_required" is Rejected.
    if let Some(rt) = result.get("resultType").and_then(Value::as_str)
        && rt == "input_required"
    {
        return Err(McpError::Rejected(
            "server requested user input (input_required)".to_string(),
        ));
    }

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
    fn parse_tool_result_handles_non_text_and_input_required() {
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

        let err = parse_tool_result(
            &json!({ "resultType": "input_required", "content": [] }),
            &cleaner,
        )
        .expect_err("input_required must be rejected");
        assert!(matches!(err, McpError::Rejected(_)));
    }
}
