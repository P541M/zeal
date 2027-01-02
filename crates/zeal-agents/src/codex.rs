//! Codex CLI adapter driving `codex app-server` over newline-delimited JSON-RPC 2.0 stdio.

use crate::process::{resolve_cli, scrubbed_child_env_allowing};
use crate::spawn_agent_with_env;
use crate::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zeal_protocol::{AdvertisedModel, BackendKind};

/// Wait for an answer or cancellation unless the caller sets a finite timeout.
pub const DEFAULT_PERMISSION_TIMEOUT: Duration = Duration::MAX;

/// Maximum wait for Codex startup handshake (`initialize`, `thread/start|resume`, `turn/start`).
pub const DEFAULT_STARTUP_TIMEOUT: Duration = crate::DEFAULT_STARTUP_TIMEOUT;

/// Provider credentials intentionally inherited by the Codex CLI on the default account.
pub(crate) const ALLOWED_ENV_VARS: &[&str] = &["OPENAI_API_KEY", "AZURE_OPENAI_API_KEY"];

/// Environment variables that could override or share a named Codex account's login or state.
const CODEX_ACCOUNT_STRIPPED_VARS: &[&str] = &[
    "OPENAI_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "CODEX_SQLITE_HOME",
    "CODEX_HOME",
];

pub(crate) fn codex_child_env(
    vars: Vec<(OsString, OsString)>,
    config_dir: Option<&std::path::Path>,
) -> Vec<(OsString, OsString)> {
    let Some(dir) = config_dir else {
        return scrubbed_child_env_allowing(vars, ALLOWED_ENV_VARS);
    };
    let mut env = scrubbed_child_env_allowing(vars, &[]);
    env.retain(|(k, _)| {
        let key = k.to_string_lossy();
        let upper = key.to_ascii_uppercase();
        !CODEX_ACCOUNT_STRIPPED_VARS.contains(&upper.as_str())
    });
    env.push((OsString::from("CODEX_HOME"), dir.as_os_str().to_os_string()));
    env
}

/// Parses one `model/list` page into its visible models and the next cursor.
#[must_use]
pub fn parse_model_list_page(result: &Value) -> Option<(Vec<AdvertisedModel>, Option<String>)> {
    let items = result.get("data")?.as_array()?;
    let mut models = Vec::with_capacity(items.len());
    for item in items {
        if item.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let raw_id = item
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| item.get("id").and_then(Value::as_str))
            .unwrap_or("");
        let Some(mut model) = crate::advertised_model(raw_id, item) else {
            continue;
        };
        model.is_default = item
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        model.reasoning_efforts = item
            .get("supportedReasoningEfforts")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| {
                        e.get("reasoningEffort")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        model.default_reasoning_effort = item
            .get("defaultReasoningEffort")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        model.input_modalities = item
            .get("inputModalities")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.as_str().filter(|s| !s.is_empty()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        models.push(model);
    }
    let next_cursor = result
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((models, next_cursor))
}

/// Codex settings that `[codex] extra_args` may change with `-c`. They only choose the
/// model and how it answers.
const SAFE_CONFIG_KEYS: &[&str] = &[
    "model",
    "model_auto_compact_token_limit",
    "model_context_window",
    "model_provider",
    "model_reasoning_effort",
    "model_reasoning_summary",
    "model_verbosity",
    "service_tier",
];

/// Accepts only `--strict-config` and `-c` with one of [`SAFE_CONFIG_KEYS`] (D6).
///
/// Zeal sends its own approval policy and sandbox for each thread, but other settings
/// still get around its permission prompts: `approvals_reviewer` lets Codex answer them,
/// `mcp_servers`, `hooks` and `notify` start programs, and `--listen` opens a second
/// control channel. New Codex releases add more, so this is a list of what is allowed.
pub fn check_extra_args(extra_args: &[String]) -> Result<(), AgentError> {
    let mut iter = extra_args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--strict-config" {
            continue;
        }
        let setting = if arg == "-c" || arg == "--config" {
            iter.next().map(String::as_str)
        } else {
            arg.strip_prefix("--config=").or_else(|| {
                arg.strip_prefix("-c")
                    .map(|rest| rest.strip_prefix('=').unwrap_or(rest))
            })
        };
        let key = setting
            .and_then(|setting| setting.split_once('='))
            .map(|(key, _)| key.trim());
        if key.is_some_and(|key| SAFE_CONFIG_KEYS.contains(&key)) {
            continue;
        }
        // Without the value, which can be a secret.
        let name = key.unwrap_or_else(|| arg.split('=').next().unwrap_or_default());
        return Err(AgentError::SpawnFailed(format!(
            "'{name}' is not allowed in [codex] extra_args, because it could bypass Zeal's \
             permission prompts. Allowed: --strict-config, and -c with {}",
            SAFE_CONFIG_KEYS.join(", ")
        )));
    }
    Ok(())
}

/// Configuration for [`CodexBackend`].
#[derive(Debug, Clone)]
pub struct CodexConfig {
    pub binary: PathBuf,
    pub extra_args: Vec<String>,
    pub permission_timeout: Duration,
    /// Maximum time allowed for the `initialize` → `thread/start|resume` → `turn/start` handshake.
    pub startup_timeout: Duration,
    /// Named account directory (`CODEX_HOME`), or `None` for the default account.
    pub config_dir: Option<PathBuf>,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("codex"),
            extra_args: Vec::new(),
            permission_timeout: DEFAULT_PERMISSION_TIMEOUT,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            config_dir: None,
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
    /// Never passes bypass flags or `approvalPolicy: "never"`, and fails on extra
    /// arguments that [`check_extra_args`] refuses.
    pub fn build_args(&self, req: &BackendTurnRequest) -> Result<Vec<String>, AgentError> {
        check_extra_args(&self.config.extra_args)?;
        let mut args = vec!["app-server".to_string()];
        args.extend(self.config.extra_args.iter().cloned());
        if req.project_config_trusted {
            return Ok(args);
        }

        let override_expr = build_untrusted_projects_override(&req.workspace_root)?;
        args.push("-c".to_string());
        args.push(override_expr);
        Ok(args)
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
            let args = self.build_args(&req)?;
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
            let env = codex_child_env(
                std::env::vars_os().collect(),
                self.config.config_dir.as_deref(),
            );

            let mut managed = spawn_agent_with_env(&mut cmd, env, req.sandbox_policy.as_ref())
                .map_err(|err| {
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

            let spawn_started = tokio::time::Instant::now();
            let mut stderr_task = tokio::spawn(async move {
                let mut buf = String::new();
                if let Some(ref mut stderr) = stderr_pipe {
                    let _ = stderr.read_to_string(&mut buf).await;
                }
                buf
            });

            let proto_res = run_jsonrpc_protocol_with_timeouts(
                BufReader::new(stdout),
                stdin,
                req,
                event_tx,
                on_permission,
                self.config.permission_timeout,
                self.config.startup_timeout,
                cancel.clone(),
            )
            .await;

            let cleanup_started = tokio::time::Instant::now();
            let stderr_text =
                crate::kill_wait_and_drain_stderr(&mut managed, &mut stderr_task, "Codex").await;
            debug!(
                total_ms = spawn_started.elapsed().as_millis() as u64,
                cleanup_ms = cleanup_started.elapsed().as_millis() as u64,
                ok = proto_res.is_ok(),
                "codex turn cleanup complete"
            );

            if let Err(err) = proto_res {
                return Err(crate::with_redacted_stderr(err, &stderr_text));
            }
            Ok(())
        })
    }
}

/// Runs the bidirectional `codex app-server` JSON-RPC 2.0 protocol over generic
/// async streams (used both in production and in recorded-transcript contract tests).
pub async fn run_jsonrpc_protocol<R, W>(
    reader: R,
    writer: W,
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
    run_jsonrpc_protocol_with_timeouts(
        reader,
        writer,
        req,
        event_tx,
        on_permission,
        permission_timeout,
        DEFAULT_STARTUP_TIMEOUT,
        cancel,
    )
    .await
}

/// Runs the Codex JSON-RPC 2.0 protocol with an explicit startup handshake timeout.
///
/// The startup deadline covers `initialize`, `thread/start|resume`, and `turn/start`.
/// Once `turn/start` is acknowledged, reads are unbounded so active model work and
/// tool runs never time out prematurely; permission waits respect `permission_timeout`.
#[allow(clippy::too_many_arguments)]
pub async fn run_jsonrpc_protocol_with_timeouts<R, W>(
    mut reader: R,
    mut writer: W,
    req: BackendTurnRequest,
    event_tx: mpsc::Sender<BackendEvent>,
    on_permission: PermissionCallback,
    permission_timeout: Duration,
    startup_timeout: Duration,
    cancel: CancellationToken,
) -> Result<(), AgentError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let proto_started = tokio::time::Instant::now();
    let startup_deadline = if startup_timeout == Duration::MAX {
        None
    } else {
        proto_started.checked_add(startup_timeout)
    };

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
    crate::write_json_line_cancellable(
        &mut writer,
        &init_req,
        crate::remaining_deadline_timeout(startup_deadline),
        &cancel,
        "Codex",
        "initialize",
    )
    .await?;

    let mut stage = ProtocolStage::AwaitingInit;
    let mut active_thread_id: Option<String> = None;
    let mut active_turn_id: Option<String> = None;
    let mut effective_model: Option<String> = None;
    let mut announced_model: Option<String> = None;
    let mut saw_first_event = false;
    let mut file_change_paths: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut saw_completed = false;
    let mut line = String::new();

    loop {
        line.clear();
        let read_res = if stage != ProtocolStage::Streaming
            && let Some(deadline) = startup_deadline
        {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    if let Some(tid) = active_thread_id.as_deref() {
                        best_effort_interrupt(&mut writer, tid, active_turn_id.as_deref()).await;
                    }
                    debug!(
                        stage = stage.label(),
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "codex turn cancelled during startup"
                    );
                    return Err(AgentError::Cancelled);
                }
                () = tokio::time::sleep_until(deadline) => {
                    debug!(
                        stage = stage.label(),
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "codex startup timed out"
                    );
                    return Err(AgentError::Protocol(format!(
                        "Codex timed out during startup waiting for {} response after {}",
                        stage.label(),
                        crate::format_timeout_duration(startup_timeout),
                    )));
                }
                res = reader.read_line(&mut line) => res,
            }
        } else {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    if let Some(tid) = active_thread_id.as_deref() {
                        best_effort_interrupt(&mut writer, tid, active_turn_id.as_deref()).await;
                    }
                    debug!(
                        stage = stage.label(),
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "codex turn cancelled"
                    );
                    return Err(AgentError::Cancelled);
                }
                res = reader.read_line(&mut line) => res,
            }
        };

        let bytes = match read_res {
            Ok(n) => n,
            Err(_) if cancel.is_cancelled() => return Err(AgentError::Cancelled),
            Err(err) => return Err(AgentError::Io(err)),
        };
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
                let raw = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| err_obj.to_string());
                let detail = zeal_protocol::redact_secrets(&raw);
                return Err(AgentError::Protocol(format!(
                    "Codex {} error: {detail}",
                    stage.label()
                )));
            }
            let result = msg.get("result").unwrap_or(&Value::Null);
            match (stage, resp_id.as_i64()) {
                (ProtocolStage::AwaitingInit, Some(1)) => {
                    debug!(
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "codex initialize acknowledged"
                    );
                    crate::write_json_line_cancellable(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "method": "initialized" }),
                        crate::remaining_deadline_timeout(startup_deadline),
                        &cancel,
                        "Codex",
                        "initialized",
                    )
                    .await?;

                    let thread_req = build_thread_request(&req);
                    crate::write_json_line_cancellable(
                        &mut writer,
                        &thread_req,
                        crate::remaining_deadline_timeout(startup_deadline),
                        &cancel,
                        "Codex",
                        "thread",
                    )
                    .await?;
                    stage = ProtocolStage::AwaitingThread;
                }
                (ProtocolStage::AwaitingThread, Some(2)) => {
                    debug!(
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "codex thread acknowledged"
                    );
                    // Codex before 0.115 reports no reviewer. Every later version does.
                    if let Some(reviewer) = result.get("approvalsReviewer")
                        && reviewer.as_str() != Some("user")
                    {
                        return Err(AgentError::Protocol(format!(
                            "Codex would send approvals to {reviewer} instead of Zeal, so the turn \
                             was stopped. A managed Codex policy may require that reviewer."
                        )));
                    }
                    let tid = result
                        .pointer("/thread/id")
                        .and_then(Value::as_str)
                        .or(req.external_session_id.as_deref())
                        .ok_or_else(|| {
                            AgentError::Protocol("Codex thread response missing thread.id".into())
                        })?
                        .to_string();
                    active_thread_id = Some(tid.clone());
                    effective_model = result
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    if event_tx
                        .send(BackendEvent::ExternalSessionId(tid.clone()))
                        .await
                        .is_err()
                    {
                        return Err(AgentError::Cancelled);
                    }
                    let turn_req = build_turn_start_request(&tid, &req);
                    crate::write_json_line_cancellable(
                        &mut writer,
                        &turn_req,
                        crate::remaining_deadline_timeout(startup_deadline),
                        &cancel,
                        "Codex",
                        "turn/start",
                    )
                    .await?;
                    stage = ProtocolStage::AwaitingTurnStart;
                }
                (ProtocolStage::AwaitingTurnStart, Some(3)) => {
                    if let Some(turn_id) = result.pointer("/turn/id").and_then(Value::as_str) {
                        active_turn_id = Some(turn_id.to_string());
                    }
                    debug!(
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "codex turn/start acknowledged"
                    );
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
                    crate::write_json_line_cancellable(
                        &mut writer,
                        &decline,
                        crate::WRITE_TIMEOUT,
                        &cancel,
                        "Codex",
                        "decline unknown request",
                    )
                    .await?;
                    continue;
                }
            };

            let reply_fut = on_permission(query);
            let reply = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    best_effort_decline(&mut writer, req_id).await;
                    if let Some(tid) = active_thread_id.as_deref() {
                        best_effort_interrupt(&mut writer, tid, active_turn_id.as_deref()).await;
                    }
                    return Err(AgentError::Cancelled);
                }
                timed = crate::wait_for_permission(permission_timeout, reply_fut) => {
                    match timed {
                        Ok(reply) => reply,
                        Err(_) => {
                            best_effort_decline(&mut writer, req_id).await;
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
            crate::write_json_line_cancellable(
                &mut writer,
                &response,
                crate::WRITE_TIMEOUT,
                &cancel,
                "Codex",
                "approval response",
            )
            .await?;
            continue;
        }

        // Handle notifications (has `method`, no `id`).
        if let Some(m) = method {
            let params = msg.get("params").unwrap_or(&Value::Null);
            // Codex is answering an approval itself, for example through a per-app reviewer.
            if m.starts_with("item/autoApprovalReview/") {
                if let Some(tid) = active_thread_id.as_deref() {
                    best_effort_interrupt(&mut writer, tid, active_turn_id.as_deref()).await;
                }
                return Err(AgentError::Protocol(
                    "Codex reviewed an approval itself instead of asking Zeal, so the turn was \
                     stopped. Check approvals_reviewer in your Codex config."
                        .into(),
                ));
            }
            // A resumed thread can report the previous turn's usage during startup.
            if m == "thread/tokenUsage/updated" {
                let turn_id = params.get("turnId").and_then(Value::as_str);
                if stage != ProtocolStage::Streaming
                    || active_turn_id
                        .as_deref()
                        .zip(turn_id)
                        .is_some_and(|(current, id)| current != id)
                {
                    continue;
                }
            }
            if m == "model/rerouted"
                && params.get("threadId").and_then(Value::as_str) == active_thread_id.as_deref()
                && let Some(to_model) = params
                    .get("toModel")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                effective_model = Some(to_model.to_string());
            }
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
                return Err(AgentError::Protocol(format!(
                    "Codex turn failed: {}",
                    zeal_protocol::redact_secrets(&detail)
                )));
            }
            for ev in map_notification(m, params) {
                let proves_output = matches!(
                    ev,
                    BackendEvent::TokenDelta(_)
                        | BackendEvent::ThinkingDelta(_)
                        | BackendEvent::ToolCallStarted { .. }
                        | BackendEvent::UsageUpdated { .. }
                );
                if proves_output {
                    if !saw_first_event {
                        saw_first_event = true;
                        debug!(
                            elapsed_ms = proto_started.elapsed().as_millis() as u64,
                            "codex first output event"
                        );
                    }
                    if let Some(model) = effective_model.as_deref()
                        && announced_model.as_deref() != Some(model)
                    {
                        if event_tx
                            .send(BackendEvent::ModelReported(model.to_string()))
                            .await
                            .is_err()
                        {
                            return Err(AgentError::Cancelled);
                        }
                        announced_model = Some(model.to_string());
                    }
                }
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

    crate::best_effort_shutdown(&mut writer).await;
    if !saw_completed {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        return Err(AgentError::Protocol(format!(
            "Codex stream ended before turn/completed (stage: {})",
            stage.label()
        )));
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

impl ProtocolStage {
    const fn label(self) -> &'static str {
        match self {
            Self::AwaitingInit => "initialize",
            Self::AwaitingThread => "thread/start",
            Self::AwaitingTurnStart => "turn/start",
            Self::Streaming => "streaming",
        }
    }
}

fn map_notification(method: &str, params: &Value) -> Vec<BackendEvent> {
    match method {
        "item/agentMessage/delta" => params
            .get("delta")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| vec![BackendEvent::TokenDelta(s.to_string())])
            .unwrap_or_default(),

        "item/reasoning/summaryTextDelta" => params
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
                        .unwrap_or_default();
                    let cwd = item
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(|c| crate::truncate_single_line(c, 200))
                        .filter(|c| !c.is_empty());
                    let summary = crate::truncate_single_line(cmd, 120);
                    let detail = if cmd.contains('\n') || cmd.len() > 120 || cwd.is_some() {
                        let mut body = crate::truncate_multiline_detail(cmd, 4096);
                        if let Some(dir) = cwd {
                            body = format!("cwd: {dir}\n{body}");
                        }
                        Some(body)
                    } else {
                        None
                    };
                    vec![BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name: "Bash".to_string(),
                        input_summary: summary.clone(),
                        target: (!summary.is_empty()).then_some(summary),
                        detail,
                    }]
                }
                "mcpToolCall" => {
                    let name =
                        |key: &str| item.get(key).and_then(Value::as_str).unwrap_or("unknown");
                    let tool_name = format!("mcp__{}__{}", name("server"), name("tool"));
                    let arguments = item.get("arguments").unwrap_or(&Value::Null);
                    let (arg_summary, _, arg_detail) =
                        crate::summarize_json_tool_input(&tool_name, arguments);
                    let target = if arg_summary.is_empty() {
                        Some(format!("{}/{}", name("server"), name("tool")))
                    } else {
                        Some(arg_summary.clone())
                    };
                    vec![BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name,
                        input_summary: arg_summary,
                        target,
                        detail: arg_detail,
                    }]
                }
                "fileChange" => {
                    let changes = item.get("changes").unwrap_or(&Value::Null);
                    let paths = extract_change_paths(changes);
                    let joined = paths.join(", ");
                    let summary = crate::truncate_single_line(&joined, 120);
                    let detail = format_change_detail(changes);
                    vec![BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name: "Edit".to_string(),
                        input_summary: summary.clone(),
                        target: (!summary.is_empty()).then_some(summary),
                        detail,
                    }]
                }
                "webSearch" => {
                    let query = item
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let summary = crate::truncate_single_line(query, 120);
                    vec![BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name: "WebSearch".to_string(),
                        input_summary: summary.clone(),
                        target: (!summary.is_empty()).then_some(summary),
                        detail: None,
                    }]
                }
                "fileRead" => {
                    let path = item
                        .get("path")
                        .or_else(|| item.get("filePath"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let summary = crate::truncate_single_line(path, 120);
                    vec![BackendEvent::ToolCallStarted {
                        call_id,
                        tool_name: "Read".to_string(),
                        input_summary: summary.clone(),
                        target: (!summary.is_empty()).then_some(summary),
                        detail: None,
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
            if !matches!(
                item_type,
                "commandExecution" | "fileChange" | "mcpToolCall" | "webSearch" | "fileRead"
            ) {
                return Vec::new();
            }
            let call_id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let exit_code = item.get("exitCode").and_then(Value::as_i64);
            let raw_status = item.get("status").and_then(Value::as_str).unwrap_or("");
            let status = match raw_status {
                "declined" => zeal_protocol::ToolCallStatus::Denied,
                "cancelled" | "canceled" | "interrupted" => {
                    zeal_protocol::ToolCallStatus::Cancelled
                }
                "failed" => zeal_protocol::ToolCallStatus::Failed,
                _ if exit_code.is_some_and(|c| c != 0) => zeal_protocol::ToolCallStatus::Failed,
                _ => zeal_protocol::ToolCallStatus::Completed,
            };
            let is_error = matches!(
                status,
                zeal_protocol::ToolCallStatus::Failed | zeal_protocol::ToolCallStatus::Denied
            );
            let raw_output = item
                .get("aggregatedOutput")
                .or_else(|| item.pointer("/error/message"))
                .or_else(|| item.get("output"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let summary = match status {
                zeal_protocol::ToolCallStatus::Denied => raw_output
                    .as_deref()
                    .map(|s| crate::truncate_single_line(s, 120))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Declined".to_string()),
                zeal_protocol::ToolCallStatus::Cancelled => "Cancelled".to_string(),
                zeal_protocol::ToolCallStatus::Failed => {
                    let first = raw_output
                        .as_deref()
                        .map(|s| crate::truncate_single_line(s, 100))
                        .filter(|s| !s.is_empty());
                    match (exit_code, first) {
                        (Some(code), Some(msg)) => format!("Exit {code}: {msg}"),
                        (Some(code), None) => format!("Exit {code}"),
                        (None, Some(msg)) => msg,
                        (None, None) => "Failed".to_string(),
                    }
                }
                _ => {
                    if let Some(code) = exit_code {
                        format!("Exit {code}")
                    } else if item_type == "fileChange" {
                        let n =
                            extract_change_paths(item.get("changes").unwrap_or(&Value::Null)).len();
                        if n == 1 {
                            "1 file changed".to_string()
                        } else if n > 1 {
                            format!("{n} files changed")
                        } else {
                            "Completed".to_string()
                        }
                    } else {
                        raw_output
                            .as_deref()
                            .map(|s| crate::truncate_single_line(s, 120))
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| raw_status.to_string())
                    }
                }
            };
            vec![BackendEvent::ToolCallCompleted {
                call_id,
                is_error,
                summary,
                status,
                output: raw_output.filter(|s| !s.is_empty()),
                total_output_bytes: None,
                truncated: false,
            }]
        }

        "thread/tokenUsage/updated" => {
            let context_window_tokens = params
                .pointer("/tokenUsage/modelContextWindow")
                .and_then(Value::as_u64)
                .filter(|&n| n > 0);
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
                context_window_tokens,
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

        "turn/plan/updated" => {
            let explanation = crate::normalize_plan_explanation(
                params.get("explanation").and_then(Value::as_str),
            );
            let raw_entries = params
                .get("plan")
                .or_else(|| params.get("entries"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let content = item
                                .get("step")
                                .or_else(|| item.get("content"))
                                .and_then(Value::as_str)?
                                .to_string();
                            let status = item
                                .get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("pending")
                                .to_string();
                            let active = item
                                .get("activeForm")
                                .or_else(|| item.get("active_form"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            Some((content, status, active))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let entries = crate::normalize_plan_entries(raw_entries);
            if entries.is_empty() {
                Vec::new()
            } else {
                vec![BackendEvent::PlanUpdated {
                    explanation,
                    entries,
                }]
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

fn format_change_detail(changes: &Value) -> Option<String> {
    let mut lines = Vec::new();
    match changes {
        Value::Array(arr) => {
            for item in arr {
                if let Some(path) = item.get("path").and_then(Value::as_str) {
                    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("update");
                    lines.push(format!("{kind}: {path}"));
                }
            }
        }
        Value::Object(map) => {
            for (path, info) in map {
                let kind = info.get("kind").and_then(Value::as_str).unwrap_or("update");
                lines.push(format!("{kind}: {path}"));
            }
        }
        _ => {}
    }
    if lines.is_empty() {
        None
    } else {
        Some(crate::truncate_multiline_detail(&lines.join("\n"), 2048))
    }
}

async fn best_effort_interrupt<W: AsyncWrite + Unpin>(
    writer: &mut W,
    thread_id: &str,
    turn_id: Option<&str>,
) {
    let mut params = json!({ "threadId": thread_id });
    if let Some(tid) = turn_id {
        params["turnId"] = json!(tid);
    }
    crate::best_effort_write_json_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 9999,
            "method": "turn/interrupt",
            "params": params,
        }),
        "Codex",
    )
    .await;
}

async fn best_effort_decline<W: AsyncWrite + Unpin>(writer: &mut W, req_id: &Value) {
    let decline = json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": { "decision": "decline" },
    });
    crate::best_effort_write_json_line(writer, &decline, "Codex").await;
}

fn build_untrusted_projects_override(
    workspace_root: &std::path::Path,
) -> Result<String, AgentError> {
    let canonical_ws = std::fs::canonicalize(workspace_root).map_err(|err| {
        AgentError::SpawnFailed(format!(
            "cannot resolve workspace '{}' for Codex trust override: {err}",
            workspace_root.display()
        ))
    })?;

    let mut ancestors: Vec<String> = Vec::new();
    let mut git_root_idx: Option<usize> = None;
    for (idx, dir) in canonical_ws.ancestors().enumerate() {
        ancestors.push(canonical_plain_utf8(dir)?);
        match std::fs::symlink_metadata(dir.join(".git")) {
            Ok(_) => {
                git_root_idx = Some(idx);
                break;
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(err) => {
                return Err(AgentError::SpawnFailed(format!(
                    "cannot inspect enclosing git root for Codex trust override: {err}"
                )));
            }
        }
    }

    // List the workspace, the enclosing Git root, and every directory between them.
    let count = git_root_idx.map_or(1, |idx| idx + 1);
    let entries: Vec<String> = ancestors
        .into_iter()
        .take(count)
        .map(|path| format!("{}={{trust_level='untrusted'}}", format_toml_key(&path)))
        .collect();
    Ok(format!("projects={{{}}}", entries.join(",")))
}

/// Removes the Windows verbatim prefix (`\\?\UNC\server\share` -> `\\server\share`,
/// `\\?\C:\...` -> `C:\...`).
#[must_use]
pub fn strip_windows_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    path.to_string()
}

fn canonical_plain_utf8(canonical: &std::path::Path) -> Result<String, AgentError> {
    let s = canonical.to_str().ok_or_else(|| {
        AgentError::SpawnFailed(
            "workspace path is not valid UTF-8 and cannot be isolated in Codex".to_string(),
        )
    })?;
    #[cfg(windows)]
    let plain = strip_windows_verbatim_prefix(s);
    #[cfg(not(windows))]
    let plain = s.to_string();
    Ok(plain)
}

fn format_toml_key(s: &str) -> String {
    if !s.contains('\'') && !s.chars().any(char::is_control) {
        return format!("'{s}'");
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\u{08}' => out.push_str(r"\b"),
            '\u{0c}' => out.push_str(r"\f"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Keeps approvals with Zeal's broker (D6) whatever the user's own Codex config says.
/// `approvalsReviewer` exists since Codex 0.115. Older versions ignore it, and the releases just
/// before it sent approvals to Codex's reviewer through the `guardian_approval` feature instead.
fn build_thread_request(req: &BackendTurnRequest) -> Value {
    if let Some(ext_id) = req.external_session_id.as_deref().filter(|s| !s.is_empty()) {
        let mut params = json!({
            "threadId": ext_id,
            "excludeTurns": true,
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "config": { "features.guardian_approval": false },
            "sandbox": "read-only",
        });
        if let Some(model) = req.model.as_deref().filter(|s| !s.is_empty()) {
            params["model"] = json!(model);
        }
        if let Some(ref bridge) = req.bridge_endpoint {
            params["mcpServers"] = json!({
                "zeal": {
                    "type": "http",
                    "url": bridge.url,
                    "headers": {
                        "Authorization": format!("Bearer {}", bridge.bearer_token),
                    }
                }
            });
        }
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "thread/resume",
            "params": params,
        })
    } else {
        let mut params = json!({
            "cwd": req.workspace_root.to_string_lossy(),
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "config": { "features.guardian_approval": false },
            "sandbox": "read-only",
        });
        if let Some(model) = req.model.as_deref().filter(|s| !s.is_empty()) {
            params["model"] = json!(model);
        }
        if let Some(ref bridge) = req.bridge_endpoint {
            params["mcpServers"] = json!({
                "zeal": {
                    "type": "http",
                    "url": bridge.url,
                    "headers": {
                        "Authorization": format!("Bearer {}", bridge.bearer_token),
                    }
                }
            });
        }
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "thread/start",
            "params": params,
        })
    }
}

fn build_turn_start_request(tid: &str, req: &BackendTurnRequest) -> Value {
    let mut params = json!({
        "threadId": tid,
        "input": [{ "type": "text", "text": req.prompt }],
        // Without this, Codex may pick its own reviewer when `model` changes the thread's model.
        "approvalsReviewer": "user",
    });
    if let Some(model) = req.model.as_deref().filter(|s| !s.is_empty()) {
        params["model"] = json!(model);
    }
    if let Some(effort) = req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("off"))
    {
        params["effort"] = json!(effort);
        params["summary"] = json!("auto");
    }
    json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "turn/start",
        "params": params,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_req(
        model: Option<&str>,
        effort: Option<&str>,
        ext_id: Option<&str>,
    ) -> BackendTurnRequest {
        BackendTurnRequest {
            session_id: "s1".to_string(),
            workspace_root: PathBuf::from("."),
            prompt: "hello".to_string(),
            external_session_id: ext_id.map(str::to_string),
            model: model.map(str::to_string),
            effort: effort.map(str::to_string),
            project_config_trusted: true,
            after_tool: None,
            sandbox_policy: None,
            protected_globs: Vec::new(),
            turn_seq: 1,
            allow_auto_compact: false,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint: None,
        }
    }

    #[test]
    fn codex_resume_and_turn_start_forward_model_and_effort() {
        let req = mk_req(Some("gpt-5.4"), Some("high"), Some("thr_1"));
        let resume = build_thread_request(&req);
        assert_eq!(resume["method"], "thread/resume");
        assert_eq!(resume["params"]["excludeTurns"], true);
        assert_eq!(resume["params"]["model"], "gpt-5.4");

        let turn = build_turn_start_request("thr_1", &req);
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["model"], "gpt-5.4");
        assert_eq!(turn["params"]["effort"], "high");
        assert_eq!(turn["params"]["summary"], "auto");

        let off_req = mk_req(Some("gpt-5.4"), Some("off"), Some("thr_1"));
        let off_turn = build_turn_start_request("thr_1", &off_req);
        assert!(off_turn["params"].get("effort").is_none());
        assert!(off_turn["params"].get("summary").is_none());

        let unset = build_turn_start_request("thr_1", &mk_req(None, None, None));
        assert!(unset["params"].get("summary").is_none());

        let future_start_req = mk_req(Some("gpt-9-future"), Some("ultra"), None);
        let start = build_thread_request(&future_start_req);
        assert_eq!(start["method"], "thread/start");
        assert_eq!(start["params"]["model"], "gpt-9-future");

        let future_resume_req = mk_req(Some("gpt-9-future"), Some("ultra"), Some("thr_2"));
        let future_resume = build_thread_request(&future_resume_req);
        assert_eq!(future_resume["method"], "thread/resume");
        assert_eq!(future_resume["params"]["model"], "gpt-9-future");

        let future_turn = build_turn_start_request("thr_2", &future_resume_req);
        assert_eq!(future_turn["method"], "turn/start");
        assert_eq!(future_turn["params"]["model"], "gpt-9-future");
        assert_eq!(future_turn["params"]["effort"], "ultra");
    }

    #[test]
    fn codex_child_env_preserves_only_openai_credentials() {
        let vars = vec![
            ("OPENAI_API_KEY".into(), "synth-oai".into()),
            ("azure_openai_api_key".into(), "synth-az".into()),
            ("ANTHROPIC_API_KEY".into(), "synth-ant".into()),
            ("GEMINI_API_KEY".into(), "synth-gem".into()),
            ("ZEAL_CONTROL_TOKEN".into(), "synth-zeal".into()),
            ("PATH".into(), "/bin".into()),
        ];
        let env = codex_child_env(vars, None);
        let has = |name: &str| env.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        assert!(has("OPENAI_API_KEY"));
        assert!(has("AZURE_OPENAI_API_KEY"));
        assert!(has("PATH"));
        assert!(!has("ANTHROPIC_API_KEY"));
        assert!(!has("GEMINI_API_KEY"));
        assert!(!has("ZEAL_CONTROL_TOKEN"));
        assert!(!has("CODEX_HOME"));
    }

    #[test]
    fn codex_child_env_with_config_dir_drops_login_overrides_and_sets_home() {
        let dir = PathBuf::from("/tmp/codex-work");
        let vars = vec![
            ("OPENAI_API_KEY".into(), "synth-oai".into()),
            ("azure_openai_api_key".into(), "synth-az".into()),
            ("CODEX_API_KEY".into(), "synth-ck".into()),
            ("CODEX_ACCESS_TOKEN".into(), "synth-at".into()),
            ("CODEX_SQLITE_HOME".into(), "/tmp/shared-sqlite".into()),
            ("CODEX_HOME".into(), "/tmp/old-home".into()),
            ("PATH".into(), "/bin".into()),
        ];
        let env = codex_child_env(vars, Some(&dir));
        let has = |name: &str| env.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        assert!(has("PATH"));
        assert!(!has("OPENAI_API_KEY"));
        assert!(!has("AZURE_OPENAI_API_KEY"));
        assert!(!has("CODEX_API_KEY"));
        assert!(!has("CODEX_ACCESS_TOKEN"));
        assert!(!has("CODEX_SQLITE_HOME"));
        let homes: Vec<_> = env
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("CODEX_HOME"))
            .map(|(_, v)| v.clone())
            .collect();
        assert_eq!(homes, vec![dir.as_os_str().to_os_string()]);
    }
}
