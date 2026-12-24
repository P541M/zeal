//! ACP v1 JSON-RPC 2.0 stdio server exposing Zeal to external editors (Zed, JetBrains).

use crate::AgentError;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

/// Streaming update emitted by an [`AcpServerHandler`] during a `session/prompt` turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpServerUpdate {
    AgentMessageChunk(String),
    AgentThoughtChunk(String),
    ToolCall {
        call_id: String,
        title: String,
        kind: String,
    },
    ToolCallUpdate {
        call_id: String,
        status: String,
        text: Option<String>,
    },
}

/// Server-side handler backing [`run_acp_server`].
pub trait AcpServerHandler: Send + Sync + 'static {
    /// Creates a new session rooted at `cwd` and returns its session ID.
    fn new_session<'a>(
        &'a self,
        cwd: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, AgentError>> + Send + 'a>>;

    /// Runs a prompt turn, streaming updates through `update_tx`, and returns the ACP `stopReason`.
    fn prompt<'a>(
        &'a self,
        session_id: String,
        prompt: String,
        update_tx: mpsc::Sender<AcpServerUpdate>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, AgentError>> + Send + 'a>>;

    /// Cancels any active turn for `session_id`.
    fn cancel<'a>(
        &'a self,
        session_id: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>>;
}

/// Runs the ACP v1 JSON-RPC 2.0 server loop over `reader` and `writer`.
///
/// Writes strictly newline-delimited JSON-RPC 2.0 frames to `writer`.
pub async fn run_acp_server<R, W, H>(
    mut reader: R,
    writer: W,
    handler: Arc<H>,
) -> Result<(), AgentError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
    H: AcpServerHandler,
{
    let writer = Arc::new(Mutex::new(writer));
    let active_turns: Arc<Mutex<HashMap<String, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut prompt_tasks = Vec::new();
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                write_jsonrpc_shared(
                    &writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("parse error: {err}") }
                    }),
                )
                .await?;
                continue;
            }
        };

        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        match method {
            "initialize" => {
                if let Some(req_id) = id {
                    write_jsonrpc_shared(
                        &writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "protocolVersion": 1,
                                "agentCapabilities": {
                                    "loadSession": false,
                                },
                                "agentInfo": {
                                    "name": "zeal",
                                    "version": env!("CARGO_PKG_VERSION"),
                                }
                            }
                        }),
                    )
                    .await?;
                }
            }
            "session/new" => {
                let cwd = params
                    .get("cwd")
                    .and_then(Value::as_str)
                    .unwrap_or(".")
                    .to_string();
                match handler.new_session(cwd).await {
                    Ok(session_id) => {
                        if let Some(req_id) = id {
                            write_jsonrpc_shared(
                                &writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": { "sessionId": session_id }
                                }),
                            )
                            .await?;
                        }
                    }
                    Err(err) => {
                        if let Some(req_id) = id {
                            write_error(&writer, req_id, -32000, &err.to_string()).await?;
                        }
                    }
                }
            }
            "session/cancel" => {
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let maybe_token = {
                    let turns = active_turns.lock().await;
                    turns.get(&session_id).cloned()
                };
                if let Some(tok) = maybe_token {
                    tok.cancel();
                }
                let _ = handler.cancel(session_id).await;
            }
            "session/prompt" => {
                let Some(req_id) = id else {
                    continue;
                };
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let prompt_text = extract_prompt_text(&params);

                let cancel = CancellationToken::new();
                {
                    let mut turns = active_turns.lock().await;
                    turns.insert(session_id.clone(), cancel.clone());
                }

                let (update_tx, mut update_rx) = mpsc::channel::<AcpServerUpdate>(64);
                let writer_updates = Arc::clone(&writer);
                let sid_updates = session_id.clone();
                let update_task = tokio::spawn(async move {
                    while let Some(upd) = update_rx.recv().await {
                        let notification = encode_update(&sid_updates, upd);
                        if write_jsonrpc_shared(&writer_updates, &notification)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });

                let handler_turn = Arc::clone(&handler);
                let writer_turn = Arc::clone(&writer);
                let turns_turn = Arc::clone(&active_turns);
                let sid_turn = session_id.clone();

                let task = tokio::spawn(async move {
                    let res = handler_turn
                        .prompt(sid_turn.clone(), prompt_text, update_tx, cancel)
                        .await;
                    let _ = update_task.await;
                    {
                        let mut turns = turns_turn.lock().await;
                        turns.remove(&sid_turn);
                    }
                    match res {
                        Ok(stop_reason) => {
                            let _ = write_jsonrpc_shared(
                                &writer_turn,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": { "stopReason": stop_reason }
                                }),
                            )
                            .await;
                        }
                        Err(AgentError::Cancelled) => {
                            let _ = write_jsonrpc_shared(
                                &writer_turn,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": { "stopReason": "cancelled" }
                                }),
                            )
                            .await;
                        }
                        Err(err) => {
                            let _ =
                                write_error(&writer_turn, req_id, -32000, &err.to_string()).await;
                        }
                    }
                });
                prompt_tasks.push(task);
            }
            other => {
                if let Some(req_id) = id {
                    write_error(
                        &writer,
                        req_id,
                        -32601,
                        &format!("method not found: {other}"),
                    )
                    .await?;
                }
            }
        }
    }

    let remaining: Vec<(String, CancellationToken)> = {
        let mut turns = active_turns.lock().await;
        turns.drain().collect()
    };
    for (sid, tok) in remaining {
        tok.cancel();
        let _ = handler.cancel(sid).await;
    }

    for task in prompt_tasks {
        let _ = task.await;
    }
    let mut w = writer.lock().await;
    let _ = w.shutdown().await;
    Ok(())
}

fn extract_prompt_text(params: &Value) -> String {
    let Some(blocks) = params.get("prompt").and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|b| {
            (b.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| b.get("text").and_then(Value::as_str))
                .flatten()
        })
        .collect();
    parts.join("\n")
}

fn encode_update(session_id: &str, update: AcpServerUpdate) -> Value {
    let body = match update {
        AcpServerUpdate::AgentMessageChunk(text) => json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }),
        AcpServerUpdate::AgentThoughtChunk(text) => json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": text },
        }),
        AcpServerUpdate::ToolCall {
            call_id,
            title,
            kind,
        } => json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call_id,
            "title": title,
            "kind": kind,
            "status": "pending",
        }),
        AcpServerUpdate::ToolCallUpdate {
            call_id,
            status,
            text,
        } => {
            let mut obj = json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": call_id,
                "status": status,
            });
            if let Some(t) = text {
                obj["content"] =
                    json!([{ "type": "content", "content": { "type": "text", "text": t } }]);
            }
            obj
        }
    };
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": body,
        }
    })
}

async fn write_error<W: AsyncWrite + Unpin>(
    writer: &Mutex<W>,
    id: Value,
    code: i64,
    message: &str,
) -> Result<(), AgentError> {
    write_jsonrpc_shared(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    )
    .await
}

async fn write_jsonrpc_shared<W: AsyncWrite + Unpin>(
    writer: &Mutex<W>,
    value: &Value,
) -> Result<(), AgentError> {
    let mut encoded = serde_json::to_string(value)
        .map_err(|err| AgentError::Protocol(format!("failed to encode ACP JSON-RPC: {err}")))?;
    encoded.push('\n');
    let mut w = writer.lock().await;
    w.write_all(encoded.as_bytes()).await?;
    w.flush().await?;
    Ok(())
}
