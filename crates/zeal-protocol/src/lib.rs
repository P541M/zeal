//! Shared IPC wire protocol types and framing for Zeal.

pub mod frame;

pub use frame::{MAX_FRAME_BYTES, ProtocolError, read_frame, write_frame};

use serde::{Deserialize, Serialize};

/// Current Zeal daemon IPC protocol version.
pub const PROTOCOL_VERSION: u32 = 3;

/// Kind of client connecting to `zeal-daemon`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientKind {
    Tui,
    Gui,
    Cli,
    Test,
}

/// Initial handshake sent by every IPC client upon connecting to the daemon.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    pub client_kind: ClientKind,
    pub control_token: String,
}

impl std::fmt::Debug for Hello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hello")
            .field("protocol_version", &self.protocol_version)
            .field("client_kind", &self.client_kind)
            .field("control_token", &"<redacted>")
            .finish()
    }
}

/// Daemon response to a client [`Hello`] handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HelloResponse {
    Accepted { daemon_pid: u32 },
    Rejected { reason: String },
}

/// Autonomy policy controlling how much freedom an agent session has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutonomyMode {
    Plan,
    Supervised,
    AutoWorkspace,
    Yolo,
}

/// Agent backend implementation driving a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    Native,
    #[default]
    Claude,
    Codex,
    Echo,
}

impl BackendKind {
    /// Returns the stable lowercase string identifier for this backend.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Echo => "echo",
        }
    }
}

/// Direct LLM API provider supported by Zeal's native agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProviderKind {
    Anthropic,
    OpenAi,
    Gemini,
}

impl LlmProviderKind {
    /// Returns the stable lowercase string identifier for this provider.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
        }
    }
}

/// Scope applied when approving a pending permission request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    #[default]
    Once,
    Session,
}

/// Final recorded decision for a tool permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

/// Summary metadata for a persisted session returned by `ListSessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub workspace_root: String,
    pub autonomy_mode: AutonomyMode,
    pub active_backend: BackendKind,
    pub model: Option<String>,
    pub created_at: i64,
}

/// Commands sent from a client (TUI, GUI, CLI, or test harness) to `zeal-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientCommand {
    CreateSession {
        workspace_root: String,
        title: Option<String>,
        #[serde(default)]
        backend: Option<BackendKind>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        autonomy_mode: Option<AutonomyMode>,
    },
    ListSessions,
    SubscribeSession {
        session_id: String,
        last_seen_seq: u64,
    },
    SendMessage {
        session_id: String,
        content: String,
    },
    CancelTurn {
        session_id: String,
    },
    ApprovePermission {
        request_id: String,
        #[serde(default)]
        scope: PermissionScope,
    },
    DenyPermission {
        request_id: String,
        reason: Option<String>,
    },
    SetAutonomyMode {
        session_id: String,
        mode: AutonomyMode,
    },
    SetSessionBackend {
        session_id: String,
        backend: BackendKind,
        model: Option<String>,
    },
    TrustWorkspace {
        workspace_id: String,
    },
    UpdateSettings {
        raw_toml: String,
    },
}

impl ClientCommand {
    /// Returns `true` if this command requires a verified human-initiated UI client
    /// (must be rejected if sent from a descendant of a daemon-spawned child process).
    #[must_use]
    pub fn is_privileged(&self) -> bool {
        matches!(
            self,
            Self::ApprovePermission { .. }
                | Self::DenyPermission { .. }
                | Self::SetAutonomyMode { .. }
                | Self::TrustWorkspace { .. }
                | Self::UpdateSettings { .. }
        )
    }
}

/// Sequenced event envelope emitted by `zeal-daemon` for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub session_id: String,
    pub seq: u64,
    pub event: ServerEvent,
}

/// Domain events broadcast from `zeal-daemon` to subscribed clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    SessionCreated {
        session_id: String,
        title: String,
    },
    SessionUpdated {
        session_id: String,
        autonomy_mode: AutonomyMode,
        active_backend: BackendKind,
        model: Option<String>,
    },
    SessionList {
        sessions: Vec<SessionSummary>,
    },
    ReplayComplete {
        session_id: String,
        last_seq: u64,
    },
    UserMessage {
        content: String,
    },
    AgentStateChanged {
        state: String,
    },
    ThinkingDelta {
        text: String,
    },
    TokenDelta {
        text: String,
    },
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
    PermissionRequested {
        request_id: String,
        session_id: String,
        tool_name: String,
        summary: String,
        detail: String,
    },
    PermissionResolved {
        request_id: String,
        decision: PermissionDecision,
        decided_by: String,
    },
    UsageUpdated {
        input_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cost_micros: Option<u64>,
    },
    RateLimitHit {
        backend: BackendKind,
        reset_at_unix: Option<i64>,
        message: String,
    },
    TurnCompleted,
    Error {
        message: String,
    },
    CommandRejected {
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_nonzero() {
        assert_eq!(PROTOCOL_VERSION, 3);
    }

    #[test]
    fn hello_debug_redacts_control_token() {
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            client_kind: ClientKind::Tui,
            control_token: secret.to_string(),
        };
        let dbg = format!("{hello:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains(secret));
    }
}
