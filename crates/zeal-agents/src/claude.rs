//! Claude Code CLI adapter driving bidirectional `stream-json` stdio with
//! `--permission-prompt-tool stdio` and `--permission-mode manual`.

use crate::process::{resolve_cli, scrubbed_child_env_allowing};
use crate::spawn_agent_with_env;
use crate::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, BridgeEndpointConfig, ChildPidCallback, PermissionCallback,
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

/// Parses the `response` object of a Claude Code `initialize` control response
/// into advertised models, preserving CLI order and skipping invalid or duplicate IDs.
#[must_use]
pub fn parse_claude_models(response: &Value) -> Option<Vec<AdvertisedModel>> {
    let items = response.get("models")?.as_array()?;
    let mut seen_ids = std::collections::HashSet::with_capacity(items.len());
    let mut models = Vec::with_capacity(items.len().min(crate::MAX_MODEL_LIST_MODELS));
    for item in items {
        if models.len() >= crate::MAX_MODEL_LIST_MODELS {
            break;
        }
        let raw_id = item.get("value").and_then(Value::as_str).unwrap_or("");
        let Some(mut model) = crate::advertised_model(raw_id, item) else {
            continue;
        };
        if !seen_ids.insert(model.id.clone()) {
            continue;
        }
        model.is_default = raw_id == "default";
        model.reasoning_efforts = item
            .get("supportedEffortLevels")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| e.as_str().filter(|s| !s.is_empty()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        models.push(model);
    }
    Some(models)
}

/// Wait for an answer or cancellation unless the caller sets a finite timeout.
pub const DEFAULT_PERMISSION_TIMEOUT: Duration = Duration::MAX;

/// Provider credentials intentionally inherited by the Claude Code CLI on the default account.
pub(crate) const ALLOWED_ENV_VARS: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// Environment variables that could override or share a named Claude account's login.
const CLAUDE_ACCOUNT_STRIPPED_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "ANTHROPIC_CONFIG_DIR",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_FEDERATION_RULE_ID",
    "CLAUDE_CONFIG_DIR",
];

pub(crate) fn claude_child_env(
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
        !CLAUDE_ACCOUNT_STRIPPED_VARS.contains(&upper.as_str())
            && !upper.starts_with("CLAUDE_CODE_USE_")
    });
    env.push((
        OsString::from("CLAUDE_CONFIG_DIR"),
        dir.as_os_str().to_os_string(),
    ));
    env
}

/// Configuration for [`ClaudeCodeBackend`].
#[derive(Debug, Clone)]
pub struct ClaudeCodeConfig {
    pub binary: PathBuf,
    pub extra_args: Vec<String>,
    pub permission_timeout: Duration,
    /// Maximum wait for prompt delivery and the first response line from Claude Code.
    pub startup_timeout: Duration,
    /// Named account directory (`CLAUDE_CONFIG_DIR`), or `None` for the default account.
    pub config_dir: Option<PathBuf>,
}

impl Default for ClaudeCodeConfig {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("claude"),
            extra_args: Vec::new(),
            permission_timeout: DEFAULT_PERMISSION_TIMEOUT,
            startup_timeout: crate::DEFAULT_STARTUP_TIMEOUT,
            config_dir: None,
        }
    }
}

/// Parsed subset of a single Claude Code `stream-json` NDJSON line.
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedClaudeLine {
    /// One or more normalized [`BackendEvent`]s extracted from the line.
    Events(Vec<BackendEvent>),
    /// Permission control request (`control_request` / `subtype == "can_use_tool"`).
    PermissionRequest {
        request_id: String,
        tool_name: String,
        input: Value,
    },
    /// Ignored/unknown event type (must never abort the turn).
    Ignored,
}

/// RAII wrapper that deletes the temporary MCP bridge config file on drop.
struct TempBridgeConfig {
    path: PathBuf,
}

impl Drop for TempBridgeConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn write_bridge_mcp_config(
    dir: &std::path::Path,
    bridge: &BridgeEndpointConfig,
) -> Result<TempBridgeConfig, AgentError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
    }
    let path = dir.join(format!("claude-{}.json", uuid::Uuid::new_v4()));
    let body = json!({
        "mcpServers": {
            "zeal": {
                "type": "http",
                "url": bridge.url,
                "headers": {
                    "Authorization": format!("Bearer {}", bridge.bearer_token),
                }
            }
        }
    });
    let bytes = serde_json::to_vec(&body)
        .map_err(|err| AgentError::Protocol(format!("serialize bridge mcp config: {err}")))?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(&bytes)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, bytes)?;
    }
    Ok(TempBridgeConfig { path })
}

/// Bespoke adapter driving the `claude` CLI over `stream-json` stdio.
#[derive(Debug, Clone)]
pub struct ClaudeCodeBackend {
    config: ClaudeCodeConfig,
}

impl ClaudeCodeBackend {
    /// Creates a new [`ClaudeCodeBackend`] with `config`.
    #[must_use]
    pub fn new(config: ClaudeCodeConfig) -> Self {
        Self { config }
    }

    /// Builds the CLI argument vector for a turn.
    ///
    /// Never passes `--dangerously-skip-permissions` or `bypassPermissions`.
    #[must_use]
    pub fn build_args(&self, req: &BackendTurnRequest) -> Vec<String> {
        self.build_args_with_bridge(req, None)
    }

    /// Builds the CLI argument vector for a turn, optionally inserting
    /// `--mcp-config <path>` before `extra_args` (and therefore before any `--`
    /// separator that could turn it into a positional argument).
    #[must_use]
    pub fn build_args_with_bridge(
        &self,
        req: &BackendTurnRequest,
        bridge_config_path: Option<&std::path::Path>,
    ) -> Vec<String> {
        let mut args = vec![
            "-p".to_string(),
            "--verbose".to_string(),
            "--input-format".to_string(),
            "stream-json".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--include-partial-messages".to_string(),
            "--permission-prompt-tool".to_string(),
            "stdio".to_string(),
            "--permission-mode".to_string(),
            "manual".to_string(),
        ];

        if let Some(ext_id) = req.external_session_id.as_deref()
            && !ext_id.is_empty()
        {
            args.push("--resume".to_string());
            args.push(ext_id.to_string());
        }

        if let Some(model) = req.model.as_deref()
            && !model.is_empty()
        {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        if let Some(effort) = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("off"))
        {
            args.push("--effort".to_string());
            args.push(effort.to_string());
        }

        if !req.project_config_trusted {
            // Isolation flags come before `extra_args` so a `--` in `extra_args`
            // cannot turn them into positional arguments.
            args.push("--setting-sources".to_string());
            args.push("user".to_string());
            args.push("--strict-mcp-config".to_string());
        }

        if let Some(path) = bridge_config_path {
            args.push("--mcp-config".to_string());
            args.push(path.to_string_lossy().into_owned());
        }

        if req.project_config_trusted {
            for extra in &self.config.extra_args {
                args.push(extra.clone());
            }
        } else {
            let mut iter = self.config.extra_args.iter().peekable();
            while let Some(arg) = iter.next() {
                if arg == "--setting-sources" {
                    let _ = iter.next();
                    continue;
                }
                if arg == "--settings" {
                    warn!("dropping --settings from extra_args while workspace is restricted");
                    let _ = iter.next();
                    continue;
                }
                if arg.starts_with("--settings=") {
                    warn!("dropping --settings from extra_args while workspace is restricted");
                    continue;
                }
                if arg.starts_with("--setting-sources=")
                    || arg.starts_with("--mcp-config=")
                    || arg == "--strict-mcp-config"
                {
                    continue;
                }
                if arg == "--mcp-config" {
                    while iter.peek().is_some_and(|next| !next.starts_with('-')) {
                        let _ = iter.next();
                    }
                    continue;
                }
                args.push(arg.clone());
            }
        }

        args
    }
}

impl AgentBackend for ClaudeCodeBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Claude
    }

    fn for_config_dir(&self, dir: &std::path::Path) -> Option<std::sync::Arc<dyn AgentBackend>> {
        let mut config = self.config.clone();
        config.config_dir = Some(dir.to_path_buf());
        Some(std::sync::Arc::new(Self::new(config)))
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
            // Inject the scoped Internal MCP Bridge via a short-lived private config file
            // so the bearer token is never exposed on process command-line arguments (D18).
            let _bridge_file = if let Some(ref bridge) = req.bridge_endpoint {
                let Some(policy) = req.sandbox_policy.as_ref() else {
                    return Err(AgentError::SpawnFailed(
                        "refusing to write MCP bridge bearer token without a sandboxed temp_dir"
                            .to_string(),
                    ));
                };
                Some(write_bridge_mcp_config(&policy.temp_dir, bridge)?)
            } else {
                None
            };
            let args =
                self.build_args_with_bridge(&req, _bridge_file.as_ref().map(|f| f.path.as_path()));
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
            let env = claude_child_env(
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

            // Immediately register child PID before sending the prompt (D18).
            if let (Some(hook), Some(pid)) = (&on_spawn, managed.id()) {
                hook(pid);
            }

            let stdin =
                managed.child_mut().stdin.take().ok_or_else(|| {
                    AgentError::SpawnFailed("claude stdin pipe missing".to_string())
                })?;
            let stdout =
                managed.child_mut().stdout.take().ok_or_else(|| {
                    AgentError::SpawnFailed("claude stdout pipe missing".to_string())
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

            let proto_res = run_stdio_protocol_with_timeouts(
                BufReader::new(stdout),
                stdin,
                req.prompt,
                event_tx,
                on_permission,
                self.config.permission_timeout,
                self.config.startup_timeout,
                cancel.clone(),
            )
            .await;

            if let Err(err) = proto_res {
                let stderr_text =
                    crate::kill_wait_and_drain_stderr(&mut managed, &mut stderr_task, "Claude")
                        .await;
                debug!(
                    total_ms = spawn_started.elapsed().as_millis() as u64,
                    ok = false,
                    "claude turn cleanup complete"
                );
                return Err(crate::with_redacted_stderr(err, &stderr_text));
            }

            let status = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let _ = crate::kill_wait_and_drain_stderr(&mut managed, &mut stderr_task, "Claude").await;
                    return Err(AgentError::Cancelled);
                }
                res = crate::wait_child_bounded(&mut managed, "Claude") => match res {
                    Some(Ok(status)) => status,
                    Some(Err(err)) => {
                        let _ = crate::kill_wait_and_drain_stderr(&mut managed, &mut stderr_task, "Claude").await;
                        return Err(AgentError::Io(err));
                    }
                    None => {
                        // Result was already delivered; kill any lingering child tree without hanging.
                        let _ = crate::kill_wait_and_drain_stderr(&mut managed, &mut stderr_task, "Claude").await;
                        return Ok(());
                    }
                },
            };
            let stderr_text = crate::drain_stderr_bounded(&mut stderr_task, "Claude").await;
            debug!(
                total_ms = spawn_started.elapsed().as_millis() as u64,
                ok = status.success(),
                "claude turn cleanup complete"
            );
            if !status.success() {
                return Err(AgentError::ProcessExited {
                    code: status.code(),
                    stderr: zeal_protocol::redact_secrets(stderr_text.trim()),
                });
            }

            Ok(())
        })
    }
}

fn extract_claude_model(value: &Value, pointer: &str) -> Option<String> {
    if value
        .get("parent_tool_use_id")
        .is_some_and(|v| !v.is_null())
        || value.get("agent_id").is_some_and(|v| !v.is_null())
    {
        return None;
    }
    let raw = value.pointer(pointer).and_then(Value::as_str)?.trim();
    if raw.is_empty() || raw == "<synthetic>" {
        return None;
    }
    Some(raw.to_string())
}

/// Parses one NDJSON line emitted by Claude Code `stream-json`.
///
/// Unknown message types return [`ParsedClaudeLine::Ignored`] so future CLI
/// additions never abort an active turn.
pub fn parse_stream_line(line: &str) -> Result<Option<ParsedClaudeLine>, AgentError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| AgentError::Protocol(format!("invalid Claude NDJSON line: {err}")))?;

    let msg_type = value.get("type").and_then(Value::as_str).unwrap_or("");
    match msg_type {
        "system" => {
            if let Some(sid) = value.get("session_id").and_then(Value::as_str)
                && !sid.is_empty()
            {
                return Ok(Some(ParsedClaudeLine::Events(vec![
                    BackendEvent::ExternalSessionId(sid.to_string()),
                ])));
            }
            Ok(Some(ParsedClaudeLine::Ignored))
        }

        // Also sent while requests are still allowed, and when paid extra usage takes over.
        "rate_limit_event" => {
            let info = value.get("rate_limit_info");
            let is_true =
                |key| info.and_then(|i| i.get(key)).and_then(Value::as_bool) == Some(true);
            let status = info.and_then(|i| i.get("status")).and_then(Value::as_str);
            if status != Some("rejected") || is_true("isUsingOverage") {
                return Ok(Some(ParsedClaudeLine::Ignored));
            }
            Ok(Some(ParsedClaudeLine::Events(vec![
                BackendEvent::RateLimitHit {
                    reset_at_unix: info.and_then(|i| i.get("resetsAt")).and_then(Value::as_i64),
                    message: "Claude usage limit reached".to_string(),
                },
            ])))
        }

        "stream_event" => {
            if value.pointer("/event/type").and_then(Value::as_str) == Some("message_start") {
                if let Some(model) = extract_claude_model(&value, "/event/message/model") {
                    return Ok(Some(ParsedClaudeLine::Events(vec![
                        BackendEvent::ModelReported(model),
                    ])));
                }
                return Ok(Some(ParsedClaudeLine::Ignored));
            }
            let delta = value.pointer("/event/delta");
            let delta_type = delta
                .and_then(|d| d.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match delta_type {
                "text_delta" => {
                    if let Some(text) = delta.and_then(|d| d.get("text")).and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        return Ok(Some(ParsedClaudeLine::Events(vec![
                            BackendEvent::TokenDelta(text.to_string()),
                        ])));
                    }
                }
                "thinking_delta" => {
                    if let Some(thinking) = delta
                        .and_then(|d| d.get("thinking"))
                        .and_then(Value::as_str)
                        && !thinking.is_empty()
                    {
                        return Ok(Some(ParsedClaudeLine::Events(vec![
                            BackendEvent::ThinkingDelta(thinking.to_string()),
                        ])));
                    }
                }
                _ => {}
            }
            Ok(Some(ParsedClaudeLine::Ignored))
        }

        "assistant" => {
            let mut events = Vec::new();
            if let Some(model) = extract_claude_model(&value, "/message/model") {
                events.push(BackendEvent::ModelReported(model));
            }
            if let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) {
                for block in blocks {
                    let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
                    if btype == "tool_use" {
                        let call_id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string();
                        let tool_name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string();
                        let input_val = block.get("input").unwrap_or(&Value::Null);
                        let (input_summary, target, detail) =
                            crate::summarize_json_tool_input(&tool_name, input_val);
                        let plan_event = if tool_name == "TodoWrite" {
                            let raw_entries = input_val
                                .get("todos")
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|item| {
                                            let content = item
                                                .get("content")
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
                            (!entries.is_empty()).then_some(BackendEvent::PlanUpdated {
                                explanation: None,
                                entries,
                            })
                        } else {
                            None
                        };
                        events.push(BackendEvent::ToolCallStarted {
                            call_id,
                            tool_name,
                            input_summary,
                            target,
                            detail,
                        });
                        if let Some(plan_ev) = plan_event {
                            events.push(plan_ev);
                        }
                    }
                }
            }
            if events.is_empty() {
                Ok(Some(ParsedClaudeLine::Ignored))
            } else {
                Ok(Some(ParsedClaudeLine::Events(events)))
            }
        }

        "user" => {
            let mut events = Vec::new();
            if let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) {
                for block in blocks {
                    let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
                    if btype == "tool_result" {
                        let call_id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_string();
                        let is_error = block
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let (summary, full_text) = extract_tool_result_text(block.get("content"));
                        let status = if is_error {
                            zeal_protocol::ToolCallStatus::Failed
                        } else {
                            zeal_protocol::ToolCallStatus::Completed
                        };
                        events.push(BackendEvent::ToolCallCompleted {
                            call_id,
                            is_error,
                            summary,
                            status,
                            output: (!full_text.is_empty()).then_some(full_text),
                            total_output_bytes: None,
                            truncated: false,
                        });
                    }
                }
            }
            if events.is_empty() {
                Ok(Some(ParsedClaudeLine::Ignored))
            } else {
                Ok(Some(ParsedClaudeLine::Events(events)))
            }
        }

        "control_request" => {
            let request_id = value
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let req_obj = value.get("request").unwrap_or(&Value::Null);
            let subtype = req_obj.get("subtype").and_then(Value::as_str).unwrap_or("");
            if subtype == "can_use_tool" && !request_id.is_empty() {
                let tool_name = req_obj
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let input = req_obj.get("input").cloned().unwrap_or(Value::Null);
                return Ok(Some(ParsedClaudeLine::PermissionRequest {
                    request_id,
                    tool_name,
                    input,
                }));
            }
            debug!(
                subtype,
                "ignoring unsupported Claude control_request subtype"
            );
            Ok(Some(ParsedClaudeLine::Ignored))
        }

        "result" => {
            let is_error = value
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let subtype = value
                .get("subtype")
                .and_then(Value::as_str)
                .unwrap_or("success");
            if is_error || (!subtype.is_empty() && subtype != "success") {
                let detail = value
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or(subtype);
                return Err(AgentError::Protocol(format!(
                    "Claude turn failed ({subtype}): {detail}"
                )));
            }
            let mut events = Vec::new();
            if let Some(usage) = value.get("usage") {
                let raw_input_tokens = usage.get("input_tokens").and_then(Value::as_u64);
                let cached_tokens = usage.get("cache_read_input_tokens").and_then(Value::as_u64);
                let cache_creation_tokens = usage
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64);
                let input_tokens = raw_input_tokens.map(|n| {
                    n.saturating_add(cached_tokens.unwrap_or(0))
                        .saturating_add(cache_creation_tokens.unwrap_or(0))
                });
                let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
                let cost_micros = value
                    .get("total_cost_usd")
                    .and_then(Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                    .map(|usd| (usd * 1_000_000.0).round() as u64);

                events.push(BackendEvent::UsageUpdated {
                    input_tokens,
                    cached_tokens,
                    output_tokens,
                    cost_micros,
                    context_window_tokens: shared_context_window(&value),
                });
            }
            events.push(BackendEvent::TurnCompleted);
            Ok(Some(ParsedClaudeLine::Events(events)))
        }

        other => {
            debug!(
                event_type = other,
                "ignoring unknown Claude stream-json event"
            );
            Ok(Some(ParsedClaudeLine::Ignored))
        }
    }
}

/// The limit every model in the turn's `modelUsage` agrees on.
// shortcut: mixed-model turns report no limit, match the main model when that matters
fn shared_context_window(result: &Value) -> Option<u64> {
    let mut windows = result
        .get("modelUsage")?
        .as_object()?
        .values()
        .map(|usage| usage.get("contextWindow").and_then(Value::as_u64));
    let first = windows.next()??;
    (first > 0 && windows.all(|window| window == Some(first))).then_some(first)
}

/// Runs the bidirectional Claude Code `stream-json` stdio state machine over
/// generic async streams (used both in production and in recorded-transcript
/// contract tests).
pub async fn run_stdio_protocol<R, W>(
    stdout_reader: R,
    stdin_writer: W,
    prompt: String,
    event_tx: mpsc::Sender<BackendEvent>,
    on_permission: PermissionCallback,
    permission_timeout: Duration,
    cancel: CancellationToken,
) -> Result<(), AgentError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    run_stdio_protocol_with_timeouts(
        stdout_reader,
        stdin_writer,
        prompt,
        event_tx,
        on_permission,
        permission_timeout,
        crate::DEFAULT_STARTUP_TIMEOUT,
        cancel,
    )
    .await
}

/// Runs the Claude Code `stream-json` stdio state machine with an explicit
/// startup timeout covering prompt write and the first non-empty output line.
///
/// Once the first line arrives, reads are unbounded so long-running thinking
/// and tool calls never time out; permission waits respect `permission_timeout`.
#[allow(clippy::too_many_arguments)]
pub async fn run_stdio_protocol_with_timeouts<R, W>(
    mut stdout_reader: R,
    mut stdin_writer: W,
    prompt: String,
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
    let prompt_frame = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": prompt,
        }
    });
    crate::write_json_line_cancellable(
        &mut stdin_writer,
        &prompt_frame,
        crate::remaining_deadline_timeout(startup_deadline),
        &cancel,
        "Claude",
        "prompt",
    )
    .await?;

    let mut line = String::new();
    let mut saw_first_line = false;
    let mut saw_turn_completed = false;

    loop {
        line.clear();
        let read_res = if !saw_first_line && let Some(deadline) = startup_deadline {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    debug!(
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "claude turn cancelled before first output"
                    );
                    return Err(AgentError::Cancelled);
                }
                () = tokio::time::sleep_until(deadline) => {
                    debug!(
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "claude startup timed out before first output"
                    );
                    return Err(AgentError::Protocol(format!(
                        "Claude timed out during startup waiting for first response after {}",
                        crate::format_timeout_duration(startup_timeout),
                    )));
                }
                res = stdout_reader.read_line(&mut line) => res,
            }
        } else {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    debug!(
                        elapsed_ms = proto_started.elapsed().as_millis() as u64,
                        "claude turn cancelled"
                    );
                    return Err(AgentError::Cancelled);
                }
                res = stdout_reader.read_line(&mut line) => res,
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
        if !saw_first_line && !line.trim().is_empty() {
            saw_first_line = true;
            debug!(
                elapsed_ms = proto_started.elapsed().as_millis() as u64,
                "claude first output line received"
            );
        }

        let parsed = match parse_stream_line(&line) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => continue,
            Err(AgentError::Protocol(msg)) if msg.starts_with("Claude turn failed") => {
                return Err(AgentError::Protocol(zeal_protocol::redact_secrets(&msg)));
            }
            Err(err) => {
                warn!(error = %err, "ignoring malformed Claude NDJSON line");
                continue;
            }
        };

        match parsed {
            ParsedClaudeLine::Ignored => {}
            ParsedClaudeLine::Events(events) => {
                for ev in events {
                    if ev == BackendEvent::TurnCompleted {
                        saw_turn_completed = true;
                    }
                    if event_tx.send(ev).await.is_err() {
                        return Err(AgentError::Cancelled);
                    }
                }
                if saw_turn_completed {
                    break;
                }
            }
            ParsedClaudeLine::PermissionRequest {
                request_id,
                tool_name,
                input,
            } => {
                let query = BackendPermissionQuery {
                    request_id: request_id.clone(),
                    tool_name,
                    input: input.clone(),
                };

                let reply_fut = on_permission(query);
                let reply = tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        let deny = build_deny_control_response(&request_id, "turn cancelled");
                        crate::best_effort_write_json_line(&mut stdin_writer, &deny, "Claude").await;
                        return Err(AgentError::Cancelled);
                    }
                    timed = crate::wait_for_permission(permission_timeout, reply_fut) => {
                        match timed {
                            Ok(reply) => reply,
                            Err(_) => {
                                let deny = build_deny_control_response(
                                    &request_id,
                                    "permission request timed out",
                                );
                                crate::best_effort_write_json_line(&mut stdin_writer, &deny, "Claude").await;
                                return Err(AgentError::PermissionTimeout);
                            }
                        }
                    }
                };

                let response_frame = match reply {
                    BackendPermissionReply::Allow { updated_input } => json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "success",
                            "request_id": request_id,
                            "response": {
                                "behavior": "allow",
                                "updatedInput": updated_input.unwrap_or(input),
                            }
                        }
                    }),
                    BackendPermissionReply::Deny { message } => {
                        build_deny_control_response(&request_id, &message)
                    }
                };
                crate::write_json_line_cancellable(
                    &mut stdin_writer,
                    &response_frame,
                    crate::WRITE_TIMEOUT,
                    &cancel,
                    "Claude",
                    "permission response",
                )
                .await?;
            }
        }
    }

    crate::best_effort_shutdown(&mut stdin_writer).await;
    if !saw_turn_completed {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        return Err(AgentError::Protocol(
            "Claude stream ended before result event".to_string(),
        ));
    }
    Ok(())
}

fn build_deny_control_response(request_id: &str, message: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": {
                "behavior": "deny",
                "message": message,
            }
        }
    })
}

fn extract_tool_result_text(content: Option<&Value>) -> (String, String) {
    let full = match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    let summary = crate::truncate_single_line(&full, 120);
    (summary, full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_bridge_mcp_config_writes_valid_json_and_cleans_up_on_drop() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bridge = BridgeEndpointConfig {
            url: "http://127.0.0.1:43210/mcp".to_string(),
            bearer_token: "secret-bridge-token".to_string(),
        };
        let cfg_dir = tmp.path().join("bridge-tmp");
        let path = {
            let guard = write_bridge_mcp_config(&cfg_dir, &bridge).expect("write config");
            let text = std::fs::read_to_string(&guard.path).expect("read config");
            let parsed: Value = serde_json::from_str(&text).expect("parse json");
            assert_eq!(parsed["mcpServers"]["zeal"]["type"], "http");
            assert_eq!(
                parsed["mcpServers"]["zeal"]["url"],
                "http://127.0.0.1:43210/mcp"
            );
            assert_eq!(
                parsed["mcpServers"]["zeal"]["headers"]["Authorization"],
                "Bearer secret-bridge-token"
            );
            guard.path.clone()
        };
        assert!(!path.exists(), "bridge config file must be removed on drop");
    }

    #[test]
    fn a_skill_call_is_summarized_by_its_name() {
        let input = serde_json::json!({ "args": "x".repeat(200), "skill": "team:review" });
        let (summary, target, _) = crate::summarize_json_tool_input("Skill", &input);
        assert_eq!(summary, "team:review");
        assert_eq!(target.as_deref(), Some("team:review"));
    }

    #[test]
    fn effort_flag_omits_off_and_passes_levels_unchanged() {
        let backend = ClaudeCodeBackend::new(ClaudeCodeConfig::default());
        let mk_req = |effort: Option<&str>| BackendTurnRequest {
            session_id: "s1".to_string(),
            workspace_root: PathBuf::from("."),
            prompt: "hi".to_string(),
            external_session_id: None,
            model: Some("claude-opus-4-6".to_string()),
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
        };

        let off_args = backend.build_args(&mk_req(Some("off")));
        assert!(!off_args.iter().any(|a| a == "--effort"), "{off_args:?}");

        for level in ["xhigh", "max", "high"] {
            let args = backend.build_args(&mk_req(Some(level)));
            let pos = args
                .iter()
                .position(|a| a == "--effort")
                .expect("missing --effort");
            assert_eq!(args[pos + 1], level);
        }
    }

    #[test]
    fn claude_child_env_preserves_only_anthropic_credentials() {
        let vars = vec![
            ("ANTHROPIC_API_KEY".into(), "synth-ant".into()),
            ("anthropic_auth_token".into(), "synth-tok".into()),
            ("OPENAI_API_KEY".into(), "synth-oai".into()),
            ("GEMINI_API_KEY".into(), "synth-gem".into()),
            ("OPENROUTER_API_KEY".into(), "synth-or".into()),
            ("ZEAL_CONTROL_TOKEN".into(), "synth-zeal".into()),
            ("PATH".into(), "/bin".into()),
        ];
        let env = claude_child_env(vars, None);
        let has = |name: &str| env.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        assert!(has("ANTHROPIC_API_KEY"));
        assert!(has("ANTHROPIC_AUTH_TOKEN"));
        assert!(has("PATH"));
        assert!(!has("OPENAI_API_KEY"));
        assert!(!has("GEMINI_API_KEY"));
        assert!(!has("OPENROUTER_API_KEY"));
        assert!(!has("ZEAL_CONTROL_TOKEN"));
        assert!(!has("CLAUDE_CONFIG_DIR"));
    }

    #[test]
    fn claude_child_env_with_config_dir_drops_login_overrides_and_sets_dir() {
        let dir = PathBuf::from("/tmp/claude-work");
        let vars = vec![
            ("ANTHROPIC_API_KEY".into(), "synth-ant".into()),
            ("anthropic_auth_token".into(), "synth-tok".into()),
            ("CLAUDE_CODE_OAUTH_TOKEN".into(), "synth-oauth".into()),
            ("CLAUDE_CODE_OAUTH_REFRESH_TOKEN".into(), "synth-ref".into()),
            (
                "CLAUDE_SECURESTORAGE_CONFIG_DIR".into(),
                "/tmp/shared".into(),
            ),
            ("ANTHROPIC_CONFIG_DIR".into(), "/tmp/shared".into()),
            ("ANTHROPIC_PROFILE".into(), "other".into()),
            ("ANTHROPIC_FEDERATION_RULE_ID".into(), "rule-1".into()),
            ("CLAUDE_CODE_USE_BEDROCK".into(), "1".into()),
            ("claude_code_use_vertex".into(), "1".into()),
            ("CLAUDE_CONFIG_DIR".into(), "/tmp/old".into()),
            ("PATH".into(), "/bin".into()),
        ];
        let env = claude_child_env(vars, Some(&dir));
        let has = |name: &str| env.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        assert!(has("PATH"));
        assert!(!has("ANTHROPIC_API_KEY"));
        assert!(!has("ANTHROPIC_AUTH_TOKEN"));
        assert!(!has("CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(!has("CLAUDE_CODE_OAUTH_REFRESH_TOKEN"));
        assert!(!has("CLAUDE_SECURESTORAGE_CONFIG_DIR"));
        assert!(!has("ANTHROPIC_CONFIG_DIR"));
        assert!(!has("ANTHROPIC_PROFILE"));
        assert!(!has("ANTHROPIC_FEDERATION_RULE_ID"));
        assert!(!has("CLAUDE_CODE_USE_BEDROCK"));
        assert!(!has("CLAUDE_CODE_USE_VERTEX"));
        let config_dirs: Vec<_> = env
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("CLAUDE_CONFIG_DIR"))
            .map(|(_, v)| v.clone())
            .collect();
        assert_eq!(config_dirs, vec![dir.as_os_str().to_os_string()]);
    }
}
