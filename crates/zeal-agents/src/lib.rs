//! Unified agent backend trait and external CLI adapters for Zeal.

pub mod acp;
pub mod acp_server;
pub mod claude;
pub mod codex;
pub mod echo;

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
use zeal_protocol::BackendKind;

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
    },
    UsageUpdated {
        input_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cost_micros: Option<u64>,
    },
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
