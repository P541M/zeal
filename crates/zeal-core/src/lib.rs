//! Core session state, event store, config, and orchestration engine for Zeal.

mod account;
pub mod acl;
mod activity;
pub mod bridge;
mod checkpoints;
pub(crate) mod code_intel;
pub mod config;
pub mod context;
pub mod engine;
pub mod extensions;
pub mod github;
pub mod handoff;
pub mod health;
pub mod hooks;
pub mod instructions;
pub mod memory;
pub mod mentions;
pub mod native_agent;
pub mod orchestrator;
pub mod paths;
pub mod permissions;
pub mod pins;
pub mod profile;
pub mod providers;
mod questions;
pub mod queue;
pub(crate) mod recovery;
pub mod review;
pub mod routing;
pub mod sandbox;
mod settings;
pub mod side_chat;
mod storage;
pub mod store;
pub mod terminal;
pub mod titles;
pub mod transport;
pub mod trust;
pub mod turn_summary;
mod turn_text;
pub mod updates;
pub mod usage;
mod worktree_location;

use std::path::PathBuf;
use thiserror::Error;

pub use acl::{replace_owner_only_file, restrict_path_to_owner, write_owner_only_file};
pub use bridge::{
    AgentCapability, BridgeDispatcher, BridgeToken, BridgeToolOutput, CapabilityRegistry,
    InternalMcpBridge,
};
pub use checkpoints::{UnsafeDefaultWorkspace, check_default_workspace};
pub use config::{
    AccountsConfig, AcpAgentEntry, AcpSettings, AppearanceConfig, BrowserSettings, BrowserViewport,
    CheckpointConfig, ClaudeSettings, CodexSettings, ContextConfig, DEFAULT_NEW_TAB_URL,
    DaemonConfig, DesktopConfig, KeybindingsConfig, LinkTarget, LiveConfig, LlmConfig,
    LoggingConfig, LspConfig, LspServerConfig, McpConfig, MemoryConfig, NotificationConfig,
    PermissionsConfig, PluginSettings, PrivacyConfig, ProvidersConfig, QueueConfig, RepoMapConfig,
    ReviewConfig, RoutingConfig, SandboxSettings, SearchProvider, SendShortcut, SideChatConfig,
    SidebarGrouping, TerminalConfig, TerminalCursorStyle, UpdateChannel, UpdateSettings,
    WorktreeConfig, ZealConfig, account_folder, add_account_toml, set_account_toml,
    set_provider_enabled_toml, web_link,
};
pub use engine::pull_requests::extract_created_pull;
pub use engine::{BackendRegistry, BrowserWatcher, CommandOutcome, CoreEngine, EngineActivity};
pub use handoff::{HandoffRecord, MAX_HANDOFF_BYTES, build_handoff_bundle};
pub use health::{
    DefaultReadiness, GitCheckpointHealth, HealthReport, NATIVE_PROVIDERS, NativeProviderStatus,
    evaluate_git_checkpoint_health, evaluate_health_report, evaluate_provider_health,
    overlay_runtime_health,
};
pub use hooks::{Hook, HookContext, HookOutcome, HookSet, HookSource, run_hook};
pub use instructions::{DisabledSkills, InstructionFile, ProjectContext, SkillMeta};
pub use native_agent::{NativeAgentBackend, native_tool_definitions};
pub use orchestrator::{DelegationRequest, DelegationResult, Orchestrator};
pub use paths::ZealPaths;
pub use permissions::{
    BrokerVerdict, BrowserAccess, BrowserActionKind, PermissionBroker, PolicyOverlay,
    ToolActionKind, ToolPermissionRequest, canonicalize_with_ancestors, redact_secrets,
};
pub use providers::{ProviderId, ProviderRow, disable_notes, provider_rows};
pub use queue::{NoopNotifier, Notifier, OsNotifier, TaskQueueScheduler};
pub use review::{parse_review_findings, select_reviewer_backend};
pub use routing::RateLimitTracker;
pub use store::{
    CheckpointRecord, EventStore, NewCheckpoint, PermissionAuditRecord, SessionRecord, TaskRecord,
    WorktreeRecord,
};
pub use titles::{DEFAULT_SESSION_TITLE, MAX_AUTO_TITLE_CHARS, derive_session_title};
pub use transport::InProcessClient;
pub use trust::{ProjectLsp, ProjectPolicy, WorkspaceTrust, workspace_key};
pub use updates::{ReleaseCheck, UpdateCheck, UpdateOutcome};
pub use zeal_llm::parse_provider_and_model;
pub use zeal_protocol::PROTOCOL_VERSION;

/// Errors returned by `zeal-core` operations.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Failed to parse a TOML configuration file.
    #[error("failed to parse config file '{}': {reason}", path.display())]
    ConfigParse {
        path: PathBuf,
        /// Line and cause, without text from the file, which can hold a token.
        reason: String,
    },

    /// Filesystem or other I/O error.
    #[error(
        "I/O error{}: {source}",
        path.as_ref()
            .map(|p| format!(" at '{}'", p.display()))
            .unwrap_or_default()
    )]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    /// Failed to apply or verify owner-only filesystem ACLs.
    #[error("ACL error: {0}")]
    Acl(String),

    /// Could not determine the current user's home directory.
    #[error("unable to determine user home directory")]
    HomeDirUnavailable,

    /// SQLite database error.
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// JSON serialization or deserialization error.
    #[error("JSON serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Referenced session ID does not exist in the event store.
    #[error("session not found: {0}")]
    SessionNotFound(String),

    /// Persisted row contained unexpected or corrupt data.
    #[error("invalid persisted data: {0}")]
    InvalidData(String),

    /// Unexpected internal runtime or synchronization error.
    #[error("internal core error: {0}")]
    Internal(String),
}
