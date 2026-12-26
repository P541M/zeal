//! MCP client and server lifecycle management for Zeal.

pub mod clean;
pub mod client;
pub mod config;
pub mod http;
pub mod manager;
pub mod rpc;
pub mod stdio;

pub use config::{McpServerConfig, Origin, ValueRef, validate};
pub use manager::{McpInUse, McpManager, McpPause};
pub use stdio::build_child_env;

use serde_json::Value;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use zeal_protocol::McpServerState;
use zeal_sandbox::SandboxPolicy;

/// Unresolved description of an MCP server.
///
/// Implements [`fmt::Debug`] manually so secret values or plain config values
/// are never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub config: McpServerConfig,
    pub origin: Origin,
    pub workspace_root: PathBuf,
    pub cwd: PathBuf,
    /// Optional OS sandbox policy applied to `stdio` servers (D20).
    /// When `None`, defaults to [`SandboxPolicy::off()`] (no quotas/FS limits,
    /// but process-tree kill-on-drop and `ZEAL_*` scrubbing remain active).
    pub sandbox_policy: Option<SandboxPolicy>,
}

impl fmt::Debug for ServerSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSpec")
            .field("name", &self.name)
            .field("config", &self.config)
            .field("origin", &self.origin)
            .field("workspace_root", &self.workspace_root)
            .field("cwd", &self.cwd)
            .field(
                "sandbox_mode",
                &self.sandbox_policy.as_ref().map(|p| p.mode),
            )
            .finish()
    }
}

/// Callback resolving `"env:NAME"` or `"secret:NAME"` references at server start time.
pub type Resolver = Arc<dyn Fn(&ValueRef) -> Result<String, String> + Send + Sync>;

/// Sanitized metadata for one tool advertised by an MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub declared_write: bool,
}

/// Sanitized text output returned by a `tools/call` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
}

/// Errors returned by the MCP client and server manager.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpError {
    #[error("failed to start MCP server: {0}")]
    Start(String),
    #[error("MCP call timed out")]
    Timeout,
    #[error("MCP server stopped: {0}")]
    Stopped(String),
    #[error("MCP call cancelled")]
    Cancelled,
    #[error("MCP server rejected request: {0}")]
    Rejected(String),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
}

/// Called when a server's tools differ from its previous start, with the server name.
pub type ToolsChanged = Arc<dyn Fn(&str) + Send + Sync>;

/// Lifecycle callbacks supplied to [`McpManager`].
#[derive(Clone)]
pub struct ManagerHooks {
    pub on_spawn: Arc<dyn Fn(u32) + Send + Sync>,
    pub on_exit: Arc<dyn Fn(u32) + Send + Sync>,
    pub tools_changed: ToolsChanged,
}

impl Default for ManagerHooks {
    fn default() -> Self {
        Self {
            on_spawn: Arc::new(|_| {}),
            on_exit: Arc::new(|_| {}),
            tools_changed: Arc::new(|_| {}),
        }
    }
}

/// Runtime timeouts and safety bounds for [`McpManager`] (spec §3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub start_timeout: Duration,
    pub probe_timeout: Duration,
    pub call_timeout: Duration,
    pub max_call_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_message_bytes: usize,
    pub max_non_json_lines: usize,
    pub max_tool_list_pages: usize,
    pub max_failed_starts: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            start_timeout: Duration::from_secs(60),
            probe_timeout: Duration::from_secs(3),
            call_timeout: Duration::from_secs(120),
            max_call_timeout: Duration::from_secs(600),
            shutdown_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_secs(600),
            max_message_bytes: 4 * 1024 * 1024,
            max_non_json_lines: 100,
            max_tool_list_pages: 20,
            max_failed_starts: 3,
        }
    }
}

/// Current status snapshot for one managed MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub name: String,
    pub state: McpServerState,
    pub tools: Vec<ToolInfo>,
    /// Number of listed tools that can't be offered.
    pub left_out: usize,
    pub detail: Option<String>,
}
