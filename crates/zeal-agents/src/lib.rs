//! Unified agent backend trait and external CLI adapters for Zeal.

pub mod acp;
pub mod acp_server;
pub mod claude;
pub mod codex;
pub mod echo;
pub mod login;
pub mod setup;

pub use zeal_process as process;
use zeal_sandbox::{SandboxError, SandboxPolicy, SandboxRunner, SandboxedChild};

pub use acp::{AcpAgentConfig, AcpBackend, builtin_acp_presets};
pub use acp_server::{AcpServerHandler, AcpServerUpdate, run_acp_server};
pub use claude::{ClaudeCodeBackend, ClaudeCodeConfig};
pub use codex::{CodexBackend, CodexConfig};
pub use echo::EchoBackend;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::{BackendKind, ToolCallStatus};

/// Errors returned by [`AgentBackend`] implementations.
#[derive(Debug, Error)]
pub enum AgentError {
    /// Failed to spawn the underlying backend subprocess.
    #[error("failed to spawn agent process: {0}")]
    SpawnFailed(String),

    /// Underlying I/O error communicating with the backend.
    #[error("agent I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Unexpected or malformed backend wire message.
    #[error("agent protocol error: {0}")]
    Protocol(String),

    /// A pending permission request timed out (fail closed).
    #[error("permission request timed out")]
    PermissionTimeout,

    /// The active turn was cancelled by the caller.
    #[error("turn cancelled")]
    Cancelled,

    /// The external backend process exited unexpectedly.
    #[error("agent process exited (code={code:?}): {stderr}")]
    ProcessExited { code: Option<i32>, stderr: String },

    /// The requested backend is not available in this environment.
    #[error("agent backend unavailable: {0}")]
    Unavailable(String),
}

/// Definition of one external tool (e.g. from an MCP server) offered for a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// Result returned by [`ExternalTools::call`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalToolOutput {
    pub content: String,
    pub is_error: bool,
    /// Picture that goes with the text. It is shown to the model and never stored.
    pub image: Option<ToolImage>,
}

impl ExternalToolOutput {
    /// A successful result with text only.
    #[must_use]
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            image: None,
        }
    }

    /// A failed result with text only.
    #[must_use]
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            image: None,
        }
    }
}

/// Picture returned by a tool. Its `Debug` output shows only the size.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolImage {
    pub media_type: String,
    pub data_base64: String,
}

impl std::fmt::Debug for ToolImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolImage")
            .field("bytes", &self.data_base64.len())
            .finish()
    }
}

/// Tools that the caller provides for one turn. Definitions do not change during the turn.
pub trait ExternalTools: Send + Sync {
    fn definitions(&self) -> &[ExternalToolDef];

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: serde_json::Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = ExternalToolOutput> + Send + 'a>>;
}

/// Cloneable handle to an [`ExternalTools`] implementation with a plain [`std::fmt::Debug`].
#[derive(Clone)]
pub struct ExternalToolSet(pub Arc<dyn ExternalTools>);

impl ExternalToolSet {
    #[must_use]
    pub fn new(tools: Arc<dyn ExternalTools>) -> Self {
        Self(tools)
    }

    #[must_use]
    pub fn definitions(&self) -> &[ExternalToolDef] {
        self.0.definitions()
    }

    pub fn call<'a>(
        &'a self,
        name: &'a str,
        input: serde_json::Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = ExternalToolOutput> + Send + 'a>> {
        self.0.call(name, input, cancel)
    }
}

impl std::fmt::Debug for ExternalToolSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalToolSet")
            .field("tools", &self.0.definitions().len())
            .finish()
    }
}

/// Ephemeral Internal MCP Bridge endpoint passed to spawned external CLI backends (D18).
/// Its `Debug` implementation always redacts `bearer_token`.
#[derive(Clone, PartialEq, Eq)]
pub struct BridgeEndpointConfig {
    pub url: String,
    pub bearer_token: String,
}

impl std::fmt::Debug for BridgeEndpointConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeEndpointConfig")
            .field("url", &self.url)
            .field("bearer_token", &"<redacted>")
            .finish()
    }
}

/// Request passed to [`AgentBackend::run_turn`].
#[derive(Debug, Clone)]
pub struct BackendTurnRequest {
    pub session_id: String,
    pub workspace_root: PathBuf,
    pub prompt: String,
    pub external_session_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `true` when the workspace has no covered project configuration or the user
    /// has trusted its current content (D19).
    pub project_config_trusted: bool,
    /// Called after each successful tool call by backends that run tools themselves.
    /// External CLIs ignore it.
    pub after_tool: Option<ToolResultCallback>,
    /// Limits for the processes of this turn (D20). A turn fails if they cannot be set up.
    pub sandbox_policy: Option<SandboxPolicy>,
    /// Protected path globs from global and trusted project policy.
    /// External CLIs ignore it.
    pub protected_globs: Vec<String>,
    /// Sequence number of the `UserMessage` event that started this turn.
    pub turn_seq: u64,
    /// Whether the backend may attempt automatic context compaction before running.
    /// Set to `false` on verification gate retries so compaction runs at most once per turn.
    pub allow_auto_compact: bool,
    /// External tools (e.g. MCP tools) offered to the native agent for this turn.
    pub external_tools: Option<ExternalToolSet>,
    /// Framed attachment blocks (mentions, promoted side chat) for this turn.
    pub attachments: Vec<String>,
    /// Optional capability-scoped Internal MCP Bridge endpoint for this turn (D18).
    pub bridge_endpoint: Option<BridgeEndpointConfig>,
}

/// Request passed to [`AgentBackend::answer`] for a one-shot side chat question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideQuestion {
    pub session_id: String,
    pub question_seq: u64,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub question: String,
    pub attachments: Vec<String>,
}

/// Token and cost usage reported by a side chat answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SideUsage {
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_micros: Option<u64>,
}

/// Outcome of a one-shot side chat question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideReply {
    pub text: Result<String, String>,
    pub provider: String,
    pub model: String,
    pub usage: Vec<SideUsage>,
}

type ToolResultFuture = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// Async callback that receives the name and input of a tool that succeeded.
/// Text it returns is appended to the result the model sees.
#[derive(Clone)]
pub struct ToolResultCallback(
    pub Arc<dyn Fn(String, serde_json::Value) -> ToolResultFuture + Send + Sync>,
);

impl std::fmt::Debug for ToolResultCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ToolResultCallback")
    }
}

/// Permission query raised by an external backend (e.g. Claude `can_use_tool`).
#[derive(Debug, Clone)]
pub struct BackendPermissionQuery {
    pub request_id: String,
    pub tool_name: String,
    pub input: serde_json::Value,
}

/// Decision returned to the backend for a [`BackendPermissionQuery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendPermissionReply {
    Allow {
        updated_input: Option<serde_json::Value>,
    },
    Deny {
        message: String,
    },
}

/// Normalized streaming event emitted by an [`AgentBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendEvent {
    ExternalSessionId(String),
    ThinkingDelta(String),
    TokenDelta(String),
    ToolCallStarted {
        call_id: String,
        tool_name: String,
        input_summary: String,
        target: Option<String>,
        detail: Option<String>,
    },
    ToolCallOutput {
        call_id: String,
        chunk: String,
        is_error: bool,
    },
    ToolCallCompleted {
        call_id: String,
        is_error: bool,
        summary: String,
        status: ToolCallStatus,
        output: Option<String>,
        total_output_bytes: Option<u64>,
        truncated: bool,
    },
    UsageUpdated {
        input_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cost_micros: Option<u64>,
        context_window_tokens: Option<u64>,
    },
    /// Raw model identifier reported by the backend during a turn.
    ModelReported(String),
    RateLimitHit {
        reset_at_unix: Option<i64>,
        message: String,
    },
    ContextCompacted {
        summary: String,
        through_seq: u64,
        tokens_before: u64,
        tokens_after: u64,
        automatic: bool,
    },
    ContextCompactionFailed {
        reason: String,
    },
    ContextTainted {
        source: String,
    },
    PlanUpdated {
        explanation: Option<String>,
        entries: Vec<zeal_protocol::PlanEntry>,
    },
    TurnCompleted,
}

/// Async callback invoked by a backend whenever a tool permission check is required.
pub type PermissionCallback = Arc<
    dyn Fn(BackendPermissionQuery) -> Pin<Box<dyn Future<Output = BackendPermissionReply> + Send>>
        + Send
        + Sync,
>;

/// Starts an agent with an explicit `OsString` environment under `policy`, or
/// without limits. Either way its whole process tree ends with the returned handle.
fn spawn_agent_with_env(
    cmd: &mut tokio::process::Command,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    policy: Option<&SandboxPolicy>,
) -> Result<SandboxedChild, SandboxError> {
    match policy {
        Some(policy) => SandboxRunner::spawn_with_env_os(cmd, env, policy),
        None => SandboxRunner::spawn_with_env_os(cmd, env, &SandboxPolicy::off()),
    }
}

/// Synchronous hook invoked immediately after a backend spawns a child process.
pub type ChildPidCallback = Arc<dyn Fn(u32) + Send + Sync>;

/// Trait implemented by all Zeal agent backends.
pub trait AgentBackend: Send + Sync {
    /// Returns the [`BackendKind`] identifier for this backend.
    fn kind(&self) -> BackendKind;

    /// This backend running as the CLI account in folder `dir`. `None`: it has no accounts.
    fn for_config_dir(&self, _dir: &std::path::Path) -> Option<std::sync::Arc<dyn AgentBackend>> {
        None
    }

    /// Executes one conversational turn, streaming [`BackendEvent`]s to `event_tx`.
    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>>;

    /// Shortens the stored conversation. Default: `Unavailable`, "<kind> manages its own context".
    fn compact<'a>(
        &'a self,
        _req: BackendTurnRequest,
        _event_tx: mpsc::Sender<BackendEvent>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let kind = self.kind().as_str();
        Box::pin(async move {
            Err(AgentError::Unavailable(format!(
                "{kind} manages its own context"
            )))
        })
    }

    /// Answers one question without tools. Default: `Unavailable`.
    fn answer<'a>(
        &'a self,
        _question: SideQuestion,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<SideReply, AgentError>> + Send + 'a>> {
        let kind = self.kind().as_str();
        Box::pin(async move {
            Err(AgentError::Unavailable(format!(
                "{kind} does not support side chat"
            )))
        })
    }
}

/// Maximum wait for an external CLI startup handshake or first output line.
pub const DEFAULT_STARTUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Maximum wait for a normal protocol frame write to flush into a child's stdin pipe.
pub(crate) const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Best-effort timeout for interrupt, decline, and shutdown writes during cancel or exit.
pub(crate) const CANCEL_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);
/// Maximum wait for a child process to exit after termination or turn result.
pub(crate) const EXIT_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Grace period to drain stderr after child termination.
pub(crate) const STDERR_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

pub(crate) fn format_timeout_duration(duration: std::time::Duration) -> String {
    if duration >= std::time::Duration::from_secs(1) {
        format!("{}s", duration.as_secs())
    } else {
        format!("{}ms", duration.as_millis())
    }
}

pub(crate) fn remaining_deadline_timeout(
    deadline: Option<tokio::time::Instant>,
) -> std::time::Duration {
    deadline
        .map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
        .unwrap_or(WRITE_TIMEOUT)
        .min(WRITE_TIMEOUT)
}

pub(crate) async fn write_json_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
    backend_label: &str,
) -> Result<(), AgentError> {
    use tokio::io::AsyncWriteExt;

    let mut encoded = serde_json::to_string(value).map_err(|err| {
        AgentError::Protocol(format!("failed to encode {backend_label} JSON: {err}"))
    })?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

pub(crate) async fn write_json_line_cancellable<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
    timeout: std::time::Duration,
    cancel: &CancellationToken,
    backend_label: &str,
    stage: &str,
) -> Result<(), AgentError> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(AgentError::Cancelled),
        res = tokio::time::timeout(timeout, write_json_line(writer, value, backend_label)) => {
            match res {
                Ok(inner) => inner,
                Err(_) => Err(AgentError::Protocol(format!(
                    "{backend_label} timed out writing {stage} after {}",
                    format_timeout_duration(timeout),
                ))),
            }
        }
    }
}

pub(crate) async fn best_effort_write_json_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
    backend_label: &str,
) {
    let _ = tokio::time::timeout(
        CANCEL_IO_TIMEOUT,
        write_json_line(writer, value, backend_label),
    )
    .await;
}

pub(crate) async fn best_effort_shutdown<W: tokio::io::AsyncWrite + Unpin>(writer: &mut W) {
    use tokio::io::AsyncWriteExt;

    let _ = tokio::time::timeout(CANCEL_IO_TIMEOUT, writer.shutdown()).await;
}

pub(crate) async fn wait_child_bounded(
    managed: &mut SandboxedChild,
    backend_label: &str,
) -> Option<Result<std::process::ExitStatus, std::io::Error>> {
    match tokio::time::timeout(EXIT_WAIT_TIMEOUT, managed.wait()).await {
        Ok(res) => Some(res),
        Err(_) => {
            tracing::warn!(
                backend = backend_label,
                timeout_ms = EXIT_WAIT_TIMEOUT.as_millis() as u64,
                "child did not exit within bounded wait"
            );
            None
        }
    }
}

pub(crate) async fn drain_stderr_bounded(
    stderr_task: &mut tokio::task::JoinHandle<String>,
    backend_label: &str,
) -> String {
    match tokio::time::timeout(STDERR_DRAIN_TIMEOUT, &mut *stderr_task).await {
        Ok(joined) => joined.unwrap_or_default(),
        Err(_) => {
            stderr_task.abort();
            tracing::debug!(
                backend = backend_label,
                timeout_ms = STDERR_DRAIN_TIMEOUT.as_millis() as u64,
                "stderr drain timed out; aborting drain task"
            );
            String::new()
        }
    }
}

pub(crate) async fn kill_wait_and_drain_stderr(
    managed: &mut SandboxedChild,
    stderr_task: &mut tokio::task::JoinHandle<String>,
    backend_label: &str,
) -> String {
    managed.kill_tree();
    if let Some(Err(err)) = wait_child_bounded(managed, backend_label).await {
        tracing::warn!(
            backend = backend_label,
            error = %err,
            "wait after kill_tree failed"
        );
    }
    drain_stderr_bounded(stderr_task, backend_label).await
}

async fn wait_for_permission<F: std::future::Future>(
    limit: std::time::Duration,
    reply: F,
) -> Result<F::Output, tokio::time::error::Elapsed> {
    if limit == std::time::Duration::MAX {
        Ok(reply.await)
    } else {
        tokio::time::timeout(limit, reply).await
    }
}

pub(crate) fn with_redacted_stderr(err: AgentError, stderr: &str) -> AgentError {
    let trimmed = stderr.trim();
    if matches!(err, AgentError::Protocol(_)) && !trimmed.is_empty() {
        AgentError::Protocol(format!(
            "{err} (stderr: {})",
            zeal_protocol::redact_secrets(trimmed)
        ))
    } else {
        err
    }
}

/// Maximum number of unique models collected from a provider CLI model list.
pub(crate) const MAX_MODEL_LIST_MODELS: usize = 500;

/// Builds a base [`zeal_protocol::AdvertisedModel`] with validated ID,
/// single-line display name (falling back to `raw_id`), and description.
pub(crate) fn advertised_model(
    raw_id: &str,
    item: &serde_json::Value,
) -> Option<zeal_protocol::AdvertisedModel> {
    use serde_json::Value;

    if raw_id.is_empty() || raw_id.len() > 200 || raw_id.chars().any(char::is_control) {
        return None;
    }
    let raw_display = item
        .get("displayName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(raw_id);
    let display_name = {
        let truncated = truncate_single_line(raw_display, 120);
        if truncated.is_empty() {
            truncate_single_line(raw_id, 120)
        } else {
            truncated
        }
    };
    let description = item
        .get("description")
        .and_then(Value::as_str)
        .map(|s| truncate_single_line(s, 200))
        .unwrap_or_default();
    Some(zeal_protocol::AdvertisedModel {
        id: raw_id.to_string(),
        display_name,
        description,
        is_default: false,
        reasoning_efforts: Vec::new(),
        default_reasoning_effort: None,
        input_modalities: Vec::new(),
        context_window_tokens: None,
    })
}

/// Truncates a string to `max_chars` on a single sanitized, secret-redacted line.
pub(crate) fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let redacted = zeal_protocol::redact_secrets(s);
    let cleaned = zeal_protocol::sanitize_single_line_text(&redacted);
    let mut iter = cleaned.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

/// Sanitizes and bounds multiline detail text (e.g. full command or JSON args)
/// to at most `max_bytes` on a UTF-8 char boundary.
pub(crate) fn truncate_multiline_detail(s: &str, max_bytes: usize) -> String {
    let redacted = zeal_protocol::redact_secrets(s);
    let cleaned = zeal_protocol::sanitize_terminal_text(&redacted);
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &trimmed[..end])
}

/// Extracts `(input_summary, target, detail)` from a structured JSON tool input.
pub(crate) fn summarize_json_tool_input(
    _tool_name: &str,
    input: &serde_json::Value,
) -> (String, Option<String>, Option<String>) {
    use serde_json::Value;

    // `Skill`: its other arguments would hide the skill name.
    if let Some(skill) = input.get("skill").and_then(Value::as_str) {
        let s = truncate_single_line(skill, 120);
        return (s.clone(), (!s.is_empty()).then_some(s), None);
    }

    if let Some(cmd) = input.get("command").and_then(Value::as_str) {
        let summary = truncate_single_line(cmd, 120);
        let cwd = input
            .get("cwd")
            .or_else(|| input.get("workdir"))
            .and_then(Value::as_str)
            .map(|c| truncate_single_line(c, 200))
            .filter(|c| !c.is_empty());
        let detail = if cmd.contains('\n') || cmd.len() > 120 || cwd.is_some() {
            let mut body = truncate_multiline_detail(cmd, 4096);
            if let Some(dir) = cwd {
                body = format!("cwd: {dir}\n{body}");
            }
            Some(body)
        } else {
            None
        };
        return (
            summary.clone(),
            (!summary.is_empty()).then_some(summary),
            detail,
        );
    }

    if let Some(pattern) = input
        .get("pattern")
        .or_else(|| input.get("query"))
        .and_then(Value::as_str)
    {
        let pat = truncate_single_line(pattern, 100);
        let scope = input
            .get("path")
            .or_else(|| input.get("file_path"))
            .and_then(Value::as_str)
            .map(|p| truncate_single_line(p, 80))
            .filter(|p| !p.is_empty());
        let target = match scope {
            Some(dir) if !pat.is_empty() => format!("{pat} in {dir}"),
            _ => pat,
        };
        let summary = truncate_single_line(&target, 120);
        return (
            summary.clone(),
            (!summary.is_empty()).then_some(summary),
            None,
        );
    }

    if let Some(path) = input
        .get("file_path")
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)
    {
        let clean_path = truncate_single_line(path, 160);
        let start = input
            .get("start_line")
            .or_else(|| input.get("offset"))
            .and_then(Value::as_u64);
        let end = input
            .get("end_line")
            .or_else(|| input.get("limit"))
            .and_then(Value::as_u64);
        let with_range = match (start, end) {
            (Some(s), Some(e)) => format!("{clean_path}:{s}-{e}"),
            (Some(s), None) => format!("{clean_path}:{s}"),
            _ => clean_path,
        };
        let summary = truncate_single_line(&with_range, 120);
        let detail = (with_range != summary).then_some(with_range.clone());
        return (
            summary,
            (!with_range.is_empty()).then_some(with_range),
            detail,
        );
    }

    if let Some(url) = input.get("url").and_then(Value::as_str) {
        let s = truncate_single_line(url, 120);
        return (s.clone(), (!s.is_empty()).then_some(s), None);
    }

    if let Some(desc) = input.get("description").and_then(Value::as_str) {
        let s = truncate_single_line(desc, 120);
        return (s.clone(), (!s.is_empty()).then_some(s), None);
    }

    if input.is_null() || input.as_object().is_some_and(|o| o.is_empty()) {
        return (String::new(), None, None);
    }
    let raw = input.to_string();
    let summary = truncate_single_line(&raw, 120);
    let detail = (raw.len() > 120).then(|| truncate_multiline_detail(&raw, 2048));
    (
        summary.clone(),
        (!summary.is_empty()).then_some(summary),
        detail,
    )
}

/// Maximum number of structured plan entries retained per update.
pub const MAX_PLAN_ENTRIES: usize = 64;
/// Maximum character length for a single plan step's content or active form.
pub const MAX_PLAN_ENTRY_CHARS: usize = 200;
/// Maximum character length for a plan update's optional explanation.
pub const MAX_PLAN_EXPLANATION_CHARS: usize = 240;

/// Maps backend-specific plan step status strings into Zeal's discrete [`zeal_protocol::PlanEntryStatus`].
#[must_use]
pub fn parse_plan_entry_status(raw: &str) -> zeal_protocol::PlanEntryStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "in_progress" | "inprogress" | "in-progress" | "running" | "active" => {
            zeal_protocol::PlanEntryStatus::InProgress
        }
        "completed" | "complete" | "done" | "finished" => zeal_protocol::PlanEntryStatus::Completed,
        "failed" | "error" => zeal_protocol::PlanEntryStatus::Failed,
        "cancelled" | "canceled" | "skipped" => zeal_protocol::PlanEntryStatus::Cancelled,
        _ => zeal_protocol::PlanEntryStatus::Pending,
    }
}

/// Normalizes an optional plan explanation string to a single bounded line.
#[must_use]
pub fn normalize_plan_explanation(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(|s| truncate_single_line(s, MAX_PLAN_EXPLANATION_CHARS))?;
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Normalizes raw plan entries from any backend into a bounded, non-empty list.
#[must_use]
pub fn normalize_plan_entries<I>(entries: I) -> Vec<zeal_protocol::PlanEntry>
where
    I: IntoIterator<Item = (String, String, Option<String>)>,
{
    let mut out = Vec::new();
    for (raw_content, raw_status, raw_active) in entries {
        if out.len() >= MAX_PLAN_ENTRIES {
            break;
        }
        let content = truncate_single_line(&raw_content, MAX_PLAN_ENTRY_CHARS);
        if content.is_empty() {
            continue;
        }
        let active_form = raw_active
            .map(|s| truncate_single_line(&s, MAX_PLAN_ENTRY_CHARS))
            .filter(|s| !s.is_empty());
        out.push(zeal_protocol::PlanEntry {
            content,
            status: parse_plan_entry_status(&raw_status),
            active_form,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_image_debug_shows_only_the_size() {
        let mut output = ExternalToolOutput::text("taken");
        output.image = Some(ToolImage {
            media_type: "image/jpeg".to_string(),
            data_base64: "PRIVATEPIXELS".to_string(),
        });
        let debug = format!("{output:?}");
        assert!(debug.contains("bytes: 13"), "{debug}");
        assert!(!debug.contains("PRIVATEPIXELS"), "{debug}");
    }

    #[test]
    fn bridge_endpoint_debug_redacts_bearer_token() {
        let ep = BridgeEndpointConfig {
            url: "http://127.0.0.1:41234/mcp".to_string(),
            bearer_token: "super-secret-token-value".to_string(),
        };
        let dbg = format!("{ep:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("super-secret-token-value"));
        assert!(dbg.contains("http://127.0.0.1:41234/mcp"));
    }

    #[test]
    fn with_redacted_stderr_attaches_sanitized_context_for_protocol_errors() {
        let err = with_redacted_stderr(
            AgentError::Protocol("stream ended".to_string()),
            "auth failed with sk-ant-api03-secretvalue123456\n",
        );
        let msg = err.to_string();
        assert!(msg.contains("stream ended"), "{msg}");
        assert!(msg.contains("auth failed"), "{msg}");
        assert!(!msg.contains("secretvalue123456"), "{msg}");

        let cancelled = with_redacted_stderr(AgentError::Cancelled, "ignored stderr");
        assert!(matches!(cancelled, AgentError::Cancelled));
    }
}
