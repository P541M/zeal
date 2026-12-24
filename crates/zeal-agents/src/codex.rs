//! Codex CLI adapter driving `codex app-server` over newline-delimited JSON-RPC 2.0 stdio.

use crate::process::{ManagedChild, apply_scrubbed_env, resolve_cli};
use crate::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use serde_json::{Value, json};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zeal_protocol::BackendKind;

/// Default timeout waiting for a user/broker permission reply before declining.
pub const DEFAULT_PERMISSION_TIMEOUT: Duration = Duration::from_secs(300);

/// Configuration for [`CodexBackend`].
#[derive(Debug, Clone)]
pub struct CodexConfig {
    pub binary: PathBuf,
    pub extra_args: Vec<String>,
    pub permission_timeout: Duration,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("codex"),
            extra_args: Vec::new(),
            permission_timeout: DEFAULT_PERMISSION_TIMEOUT,
        }
    }
}

/// Bespoke adapter driving `codex app-server` via JSON-RPC 2.0 over stdio.
#[derive(Debug, Clone)]
pub struct CodexBackend {
    config: CodexConfig,
}

impl CodexBackend {
    /// Creates a new [`CodexBackend`] with `config`.
    #[must_use]
    pub fn new(config: CodexConfig) -> Self {
        Self { config }
    }

    /// Builds the CLI argument vector for spawning `codex app-server`.
    ///
    /// Never passes bypass flags or `approvalPolicy: "never"`.
    #[must_use]
    pub fn build_args(&self) -> Vec<String> {
        let mut args = vec!["app-server".to_string()];
        for extra in &self.config.extra_args {
            args.push(extra.clone());
        }
        args
    }
}

impl AgentBackend for CodexBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Codex
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let args = self.build_args();
            let program = resolve_cli(&self.config.binary, &req.workspace_root).map_err(|err| {
                AgentError::SpawnFailed(format!(
                    "failed to spawn '{}': {err}",
                    self.config.binary.display()
                ))
            })?;
            let mut cmd = Command::new(program);
            cmd.args(&args)
                .current_dir(&req.workspace_root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            apply_scrubbed_env(&mut cmd);

            let mut managed = ManagedChild::spawn(&mut cmd).map_err(|err| {
                AgentError::SpawnFailed(format!(
                    "failed to spawn '{}': {err}",
                    self.config.binary.display()
                ))
            })?;

            // Immediately register child PID before sending requests (D18).
            if let (Some(hook), Some(pid)) = (&on_spawn, managed.id()) {
                hook(pid);
            }

            let stdin =
                managed.child_mut().stdin.take().ok_or_else(|| {
                    AgentError::SpawnFailed("codex stdin pipe missing".to_string())
                })?;
            let stdout =
                managed.child_mut().stdout.take().ok_or_else(|| {
                    AgentError::SpawnFailed("codex stdout pipe missing".to_string())
                })?;
            let mut stderr_pipe = managed.child_mut().stderr.take();

            let stderr_task = tokio::spawn(async move {
                let mut buf = String::new();
                if let Some(ref mut stderr) = stderr_pipe {
                    let _ = stderr.read_to_string(&mut buf).await;
                }
                buf
            });

            let proto_res = run_jsonrpc_protocol(
                BufReader::new(stdout),
                stdin,
                req,
                event_tx,
                on_permission,
                self.config.permission_timeout,
                cancel.clone(),
            )
            .await;

            managed.kill_tree();
            let _ = managed.wait().await;
            let stderr_text = stderr_task.await.unwrap_or_default();

            if let Err(err) = proto_res {
                if matches!(err, AgentError::Protocol(_)) && !stderr_text.trim().is_empty() {
                    return Err(AgentError::Protocol(format!(
                        "{err} (stderr: {})",
                        stderr_text.trim()
                    )));
                }
                return Err(err);
            }
            Ok(())
        })
    }
}

/// Runs the bidirectional `codex app-server` JSON-RPC 2.0 protocol over generic
/// async streams (used both in production and in recorded-transcript contract tests).
pub async fn run_jsonrpc_protocol<R, W>(
    mut reader: R,
    mut writer: W,
    req: BackendTurnRequest,
    event_tx: mpsc::Sender<BackendEvent>,
    on_permission: PermissionCallback,
    permission_timeout: Duration,
    cancel: CancellationToken,
) -> Result<(), AgentError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "zeal",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    write_jsonrpc(&mut writer, &init_req).await?;

    let mut stage = ProtocolStage::AwaitingInit;
    let mut active_thread_id: Option<String> = None;
    let mut active_turn_id: Option<String> = None;
    let mut file_change_paths: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut saw_completed = false;
    let mut line = String::new();

    loop {
        line.clear();
        let read_res = tokio::select! {
            () = cancel.cancelled() => {
                if let Some(tid) = active_thread_id.as_deref() {
                    let _ = send_turn_interrupt(&mut writer, tid, active_turn_id.as_deref()).await;
                }
                return Err(AgentError::Cancelled);
            }
            res = reader.read_line(&mut line) => res,
        };

        let bytes = read_res?;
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
                warn!(error = %err, "ignoring malformed Codex JSON-RPC line");
                continue;
            }
        };

        let id = msg.get("id");
        let method = msg.get("method").and_then(Value::as_str);

        // Handle JSON-RPC responses to our client requests (no `method`, has `id`).
        if method.is_none()
            && let Some(resp_id) = id
        {
            if let Some(err_obj) = msg.get("error") {
                return Err(AgentError::Protocol(format!(
                    "Codex RPC error on id {resp_id}: {err_obj}"
                )));
            }
            let result = msg.get("result").unwrap_or(&Value::Null);
            match (stage, resp_id.as_i64()) {
                (ProtocolStage::AwaitingInit, Some(1)) => {
                    write_jsonrpc(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "method": "initialized" }),
                    )
                    .await?;

                    let thread_req = if let Some(ext_id) =
                        req.external_session_id.as_deref().filter(|s| !s.is_empty())
                    {
                        json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "thread/resume",
                            "params": {
                                "threadId": ext_id,
                                "approvalPolicy": "on-request",
                            }
                        })
                    } else {
                        let mut params = json!({
                            "cwd": req.workspace_root.to_string_lossy(),
                            "approvalPolicy": "on-request",
                        });
                        if let Some(model) = req.model.as_deref().filter(|s| !s.is_empty()) {
                            params["model"] = json!(model);
                        }
                        json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "thread/start",
                            "params": params,
                        })
                    };
                    write_jsonrpc(&mut writer, &thread_req).await?;
                    stage = ProtocolStage::AwaitingThread;
                }
                (ProtocolStage::AwaitingThread, Some(2)) => {
                    let tid = result
                        .pointer("/thread/id")
                        .and_then(Value::as_str)
                        .or(req.external_session_id.as_deref())
                        .ok_or_else(|| {
                            AgentError::Protocol("Codex thread response missing thread.id".into())
                        })?
                        .to_string();
                    active_thread_id = Some(tid.clone());
                    if event_tx
                        .send(BackendEvent::ExternalSessionId(tid.clone()))
                        .await
                        .is_err()
                    {
                        return Err(AgentError::Cancelled);
                    }
                    let turn_req = json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "turn/start",
                        "params": {
                            "threadId": tid,
                            "input": [{ "type": "text", "text": req.prompt }],
                        }
                    });
                    write_jsonrpc(&mut writer, &turn_req).await?;
                    stage = ProtocolStage::AwaitingTurnStart;
                }
                (ProtocolStage::AwaitingTurnStart, Some(3)) => {
                    if let Some(turn_id) = result.pointer("/turn/id").and_then(Value::as_str) {
                        active_turn_id = Some(turn_id.to_string());
                    }
                    stage = ProtocolStage::Streaming;
                }
                _ => {
                    debug!(id = %resp_id, "ignoring unexpected Codex JSON-RPC response");
                }
            }
            continue;
        }

        // Handle server-initiated approval requests (has both `id` and `method`).
        if let (Some(req_id), Some(m)) = (id, method) {
            let params = msg.get("params").unwrap_or(&Value::Null);
            let query = match m {
                "item/commandExecution/requestApproval" => {
                    let command = params
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let cwd = params
                        .get("cwd")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    BackendPermissionQuery {
                        request_id: req_id.to_string(),
                        tool_name: "Bash".to_string(),
                        input: json!({
                            "command": command,
                            "cwd": cwd,
                        }),
                    }
                }
                "item/fileChange/requestApproval" => {
                    let changes = params.get("changes").cloned().unwrap_or(Value::Null);
                    let mut paths = extract_change_paths(&changes);
                    if let Some(item_id) = params.get("itemId").and_then(Value::as_str)
                        && let Some(cached) = file_change_paths.get(item_id)
                    {
                        for p in cached {
                            if !paths.contains(p) {
                                paths.push(p.clone());
                            }
                        }
                    }
                    if let Some(grant_root) = params
                        .get("grantRoot")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        let gr = grant_root.to_string();
                        if !paths.contains(&gr) {
                            paths.push(gr);
                        }
                    }
                    BackendPermissionQuery {
                        request_id: req_id.to_string(),
                        tool_name: "Edit".to_string(),
                        input: json!({
                            "paths": paths,
                            "changes": changes,
                        }),
                    }
                }
                other => {
                    debug!(method = other, "declining unknown Codex server request");
                    let decline = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "decision": "decline" },
                    });
                    write_jsonrpc(&mut writer, &decline).await?;
                    continue;
                }
            };

            let reply_fut = on_permission(query);
            let reply = tokio::select! {
                () = cancel.cancelled() => {
                    let decline = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "decision": "decline" },
                    });
                    let _ = tokio::time::timeout(
                        Duration::from_millis(250),
                        write_jsonrpc(&mut writer, &decline),
                    ).await;
                    if let Some(tid) = active_thread_id.as_deref() {
                        let _ = tokio::time::timeout(
                            Duration::from_millis(250),
                            send_turn_interrupt(&mut writer, tid, active_turn_id.as_deref()),
                        ).await;
                    }
                    return Err(AgentError::Cancelled);
                }
                timed = tokio::time::timeout(permission_timeout, reply_fut) => {
                    match timed {
                        Ok(reply) => reply,
                        Err(_) => {
                            let decline = json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": { "decision": "decline" },
                            });
                            let _ = tokio::time::timeout(
                                Duration::from_millis(250),
                                write_jsonrpc(&mut writer, &decline),
                            ).await;
                            return Err(AgentError::PermissionTimeout);
                        }
                    }
                }
            };

            let decision = match reply {
                BackendPermissionReply::Allow { .. } => "accept",
                BackendPermissionReply::Deny { .. } => "decline",
            };
            let response = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "decision": decision },
            });
            write_jsonrpc(&mut writer, &response).await?;
            continue;
        }

        // Handle notifications (has `method`, no `id`).
        if let Some(m) = method {
            let params = msg.get("params").unwrap_or(&Value::Null);
            if m == "item/started"
                && let Some(item) = params.get("item")
                && item.get("type").and_then(Value::as_str) == Some("fileChange")
                && let Some(item_id) = item.get("id").and_then(Value::as_str)
            {
                let paths = extract_change_paths(item.get("changes").unwrap_or(&Value::Null));
                if !paths.is_empty() {
                    file_change_paths.insert(item_id.to_string(), paths);
                }
            }
            if m == "turn/completed"
                && params.pointer("/turn/status").and_then(Value::as_str) == Some("failed")
            {
                let detail = params
                    .pointer("/turn/error/message")
                    .or_else(|| params.pointer("/turn/error"))
                    .and_then(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .or_else(|| Some(v.to_string()))
                    })
                    .unwrap_or_else(|| "turn failed".to_string());
                return Err(AgentError::Protocol(format!("Codex turn failed: {detail}")));
            }
            for ev in map_notification(m, params) {
                if ev == BackendEvent::TurnCompleted {
                    saw_completed = true;
                }
                if event_tx.send(ev).await.is_err() {
                    return Err(AgentError::Cancelled);
                }
            }
            if saw_completed {
                break;
            }
        }
    }

    let _ = writer.shutdown().await;
    if !saw_completed {
        return Err(AgentError::Protocol(
            "Codex stream ended before turn/completed".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolStage {
    AwaitingInit,
    AwaitingThread,
    AwaitingTurnStart,
    Streaming,
}

fn map_notification(method: &str, params: &Value) -> Vec<BackendEvent> {
    match method {
        "item/agentMessage/delta" => params
            .get("delta")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| vec![BackendEvent::TokenDelta(s.to_string())])
            .unwrap_or_default(),

        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => params
            .get("delta")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| vec![BackendEvent::ThinkingDelta(s.to_string())])
            .unwrap_or_default(),

        "item/started" => {
            let Some(item) = params.get("item") else {
                return Vec::new();
            };
            let call_id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            match item_type {
                "commandExecution" => {
                    let cmd = item
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    vec![BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name: "Bash".to_string(),
                        input_summary: truncate_chars(&cmd, 120),
                    }]
                }
                "fileChange" => {
                    let paths = extract_change_paths(item.get("changes").unwrap_or(&Value::Null));
                    vec![BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name: "Edit".to_string(),
                        input_summary: truncate_chars(&paths.join(", "), 120),
                    }]
                }
                _ => Vec::new(),
            }
        }

        "item/commandExecution/outputDelta" => {
            let call_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            params
                .get("delta")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|chunk| {
                    vec![BackendEvent::ToolCallOutput {
                        call_id,
                        chunk: chunk.to_string(),
                        is_error: false,
                    }]
                })
                .unwrap_or_default()
        }

        "item/completed" => {
            let Some(item) = params.get("item") else {
                return Vec::new();
            };
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            if !matches!(item_type, "commandExecution" | "fileChange") {
                return Vec::new();
            }
            let call_id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let exit_code = item.get("exitCode").and_then(Value::as_i64);
            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
            let is_error = exit_code.is_some_and(|c| c != 0) || status == "failed";
            let summary = item
                .get("aggregatedOutput")
                .and_then(Value::as_str)
                .map(|s| truncate_chars(s, 120))
                .unwrap_or_else(|| status.to_string());
            vec![BackendEvent::ToolCallCompleted {
                call_id,
                is_error,
                summary,
            }]
        }

        "thread/tokenUsage/updated" => {
            let last = params
                .pointer("/tokenUsage/last")
                .or_else(|| params.get("tokenUsage"));
            let Some(u) = last else {
                return Vec::new();
            };
            vec![BackendEvent::UsageUpdated {
                input_tokens: u.get("inputTokens").and_then(Value::as_u64),
                cached_tokens: u.get("cachedInputTokens").and_then(Value::as_u64),
                output_tokens: u.get("outputTokens").and_then(Value::as_u64),
                cost_micros: None,
            }]
        }

        "account/rateLimits/updated" => {
            let reset_at_unix = params
                .pointer("/rateLimits/primary/resetsAt")
                .or_else(|| params.pointer("/rateLimits/secondary/resetsAt"))
                .and_then(Value::as_i64);
            let primary_used = params
                .pointer("/rateLimits/primary/usedPercent")
                .and_then(Value::as_f64);
            let secondary_used = params
                .pointer("/rateLimits/secondary/usedPercent")
                .and_then(Value::as_f64);
            let primary_hit = primary_used.is_some_and(|p| p >= 100.0);
            let secondary_hit = secondary_used.is_some_and(|p| p >= 100.0);
            if primary_hit || secondary_hit {
                let message = params
                    .pointer("/rateLimits/message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let pct = primary_used.or(secondary_used).unwrap_or(100.0);
                        format!("rate limit window at {pct:.0}%")
                    });
                vec![BackendEvent::RateLimitHit {
                    reset_at_unix,
                    message,
                }]
            } else {
                Vec::new()
            }
        }

        "turn/completed" => vec![BackendEvent::TurnCompleted],

        other => {
            debug!(method = other, "ignoring unknown Codex notification");
            Vec::new()
        }
    }
}

fn extract_change_paths(changes: &Value) -> Vec<String> {
    match changes {
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| item.get("path").and_then(Value::as_str).map(str::to_string))
            .collect(),
        Value::Object(map) => map.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

async fn send_turn_interrupt<W: AsyncWrite + Unpin>(
    writer: &mut W,
    thread_id: &str,
    turn_id: Option<&str>,
) -> Result<(), AgentError> {
    let mut params = json!({ "threadId": thread_id });
    if let Some(tid) = turn_id {
        params["turnId"] = json!(tid);
    }
    write_jsonrpc(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 9999,
            "method": "turn/interrupt",
            "params": params,
        }),
    )
    .await
}

async fn write_jsonrpc<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &Value,
) -> Result<(), AgentError> {
    let mut encoded = serde_json::to_string(value)
        .map_err(|err| AgentError::Protocol(format!("failed to encode Codex JSON-RPC: {err}")))?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let first_line = s.lines().next().unwrap_or("");
    let mut iter = first_line.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}
