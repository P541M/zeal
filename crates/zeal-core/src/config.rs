use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use zeal_mcp::{McpServerConfig, Origin, ValueRef};
use zeal_protocol::{AutonomyMode, BackendKind, SandboxMode};

/// Default daemon idle shutdown timeout in seconds (5 minutes).
pub const DEFAULT_IDLE_SHUTDOWN_SECS: u64 = 300;

/// Daemon lifecycle configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    /// Seconds of inactivity with no attached clients before the daemon shuts
    /// down automatically. `None` disables idle shutdown. Defaults to
    /// `Some(300)` (5 minutes).
    pub idle_shutdown_secs: Option<u64>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            idle_shutdown_secs: Some(DEFAULT_IDLE_SHUTDOWN_SECS),
        }
    }
}

/// Diagnostic logging configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    /// Minimum log level filter (e.g. `"error"`, `"warn"`, `"info"`, `"debug"`,
    /// `"trace"`). Defaults to `"info"`.
    pub level: String,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
        }
    }
}

/// Permission broker policy configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionsConfig {
    /// Default autonomy mode assigned to newly created sessions when not specified.
    pub default_mode: AutonomyMode,
    /// Command prefixes auto-allowed in `AutoWorkspace` mode (unless chained/redirected
    /// or matching `shell_denylist`).
    pub shell_allowlist: Vec<String>,
    /// Command patterns always denied by the broker across modes.
    pub shell_denylist: Vec<String>,
    /// Additional protected path globs (filename or relative path suffix patterns)
    /// that must never be auto-approved.
    pub extra_protected_globs: Vec<String>,
    /// MCP tool patterns auto-allowed in `AutoWorkspace` and `Yolo` modes (never applies
    /// to `project-` servers).
    pub mcp_allowlist: Vec<String>,
    /// MCP tool patterns always denied across all modes and mentions.
    pub mcp_denylist: Vec<String>,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        Self {
            default_mode: AutonomyMode::Supervised,
            shell_allowlist: vec![
                "cargo test".to_string(),
                "cargo check".to_string(),
                "cargo clippy".to_string(),
                "cargo fmt".to_string(),
                "git status".to_string(),
                "git diff".to_string(),
                "git log".to_string(),
            ],
            shell_denylist: vec![
                "rm -rf /".to_string(),
                "git push --force".to_string(),
                "git reset --hard".to_string(),
            ],
            extra_protected_globs: Vec::new(),
            mcp_allowlist: Vec::new(),
            mcp_denylist: Vec::new(),
        }
    }
}

/// Configuration for Zeal's native direct-API Rust agent (`zeal-llm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// Default model identifier (supports optional `anthropic/`, `openai/`, `gemini/` prefix).
    pub default_model: String,
    /// Maximum output tokens per LLM call.
    pub max_tokens: u32,
    /// Maximum agentic tool-calling loop iterations per turn.
    pub max_steps: usize,
    /// Enable prompt caching hints (e.g. Anthropic `cache_control`) when supported.
    pub prompt_caching: bool,
    /// Optional base URL override for Anthropic API (primarily for proxies / tests).
    pub anthropic_base_url: Option<String>,
    /// Optional base URL override for OpenAI API.
    pub openai_base_url: Option<String>,
    /// Optional base URL override for Google Gemini API.
    pub gemini_base_url: Option<String>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            default_model: "claude-sonnet-4-20250514".to_string(),
            max_tokens: 8192,
            max_steps: 25,
            prompt_caching: true,
            anthropic_base_url: None,
            openai_base_url: None,
            gemini_base_url: None,
        }
    }
}

/// Optional configuration for the Codex CLI adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexSettings {
    /// Path or binary name for `codex` (defaults to `"codex"` on PATH).
    pub binary: Option<String>,
    /// Extra CLI arguments appended after `app-server`.
    pub extra_args: Vec<String>,
}

/// Configuration for one custom ACP agent executable (`[acp.agents.<name>]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpAgentEntry {
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

/// Generic ACP adapter settings (`[acp]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpSettings {
    /// Default ACP agent name when `--acp-agent` is omitted.
    pub default_agent: String,
    /// Named custom ACP agent definitions.
    pub agents: HashMap<String, AcpAgentEntry>,
}

impl Default for AcpSettings {
    fn default() -> Self {
        Self {
            default_agent: "agy".to_string(),
            agents: HashMap::new(),
        }
    }
}

/// Shadow Git checkpoint configuration (`[checkpoints]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckpointConfig {
    /// Take checkpoints before turns and shell commands. While enabled, a shell
    /// command that cannot be checkpointed always asks for approval.
    pub enabled: bool,
    /// Absolute path of the `git` executable (defaults to searching `PATH`).
    pub git_binary: Option<PathBuf>,
    /// Files larger than this many MiB are not checkpointed.
    pub max_file_mb: u64,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            git_binary: None,
            max_file_mb: 10,
        }
    }
}

/// OS-level process-tree sandboxing settings (`[sandbox]`, D20).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxSettings {
    /// Enforcement mode for PTY shells and external CLI subprocesses. Writes are only
    /// limited on macOS, and on Linux with `bwrap`; `read_only` is refused elsewhere.
    pub mode: SandboxMode,
    /// Whether sandboxed subprocesses may access the network. `false` is refused where
    /// it cannot be enforced, like `read_only`.
    pub allow_network: bool,
    /// Further directories that subprocesses may write to, such as toolchain caches.
    pub extra_writable_roots: Vec<PathBuf>,
    /// Optional per-job memory limit in MiB (Windows Job Objects).
    pub max_memory_mb: Option<u64>,
    /// Optional per-job active process count limit (Windows Job Objects).
    pub max_processes: Option<u32>,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            mode: SandboxMode::WorkspaceWrite,
            allow_network: true,
            extra_writable_roots: Vec::new(),
            max_memory_mb: None,
            // High enough for parallel builds, low enough to stop a fork bomb.
            max_processes: Some(512),
        }
    }
}

/// Repository map configuration (`[repo_map]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoMapConfig {
    /// Include a ranked repository symbol map in the native agent's system prompt.
    pub enabled: bool,
    /// Maximum characters for the repository map body (capped at 20,000 when used).
    pub max_chars: usize,
}

impl Default for RepoMapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_chars: 6000,
        }
    }
}

/// Reactive rate-limit fallback routing settings (`[routing]`, D13, D14).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingConfig {
    /// Ordered list of backends tried when resolving an available backend.
    pub fallback_order: Vec<BackendKind>,
    /// Default cooldown duration in seconds when a rate-limit event omits `reset_at_unix`.
    pub default_cooldown_secs: u64,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            fallback_order: vec![
                BackendKind::Claude,
                BackendKind::Codex,
                BackendKind::Native,
                BackendKind::Acp,
            ],
            default_cooldown_secs: 300,
        }
    }
}

/// Context window and compaction configuration (`[context]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextConfig {
    /// Automatically compact finished turns before a request exceeds the threshold.
    pub auto_compact: bool,
    /// Optional explicit token budget; defaults to the model's context window when unset.
    pub budget_tokens: Option<u32>,
    /// Percentage of usable budget at which automatic compaction triggers (clamped to 20..=90).
    pub compact_at_percent: u8,
    /// Maximum number of recent finished turns kept verbatim during compaction.
    pub keep_recent_turns: usize,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            auto_compact: true,
            budget_tokens: None,
            compact_at_percent: 80,
            keep_recent_turns: 3,
        }
    }
}

/// Scoped memory configuration (`[memory]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    /// Enable memory tools and prompt injection in native agent sessions.
    pub enabled: bool,
    /// Maximum characters of memories injected at the start of a turn.
    pub max_inject_chars: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_inject_chars: 2000,
        }
    }
}

/// Configuration for one language server under `[lsp.servers.<name>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LspServerConfig {
    /// Program and arguments. Empty is only valid for the built-in `rust` server.
    pub command: Vec<String>,
    /// File extensions handled by this server (without leading dot).
    pub extensions: Vec<String>,
    /// LSP `languageId` (defaults to the server name when omitted).
    pub language_id: Option<String>,
}

/// Language server configuration (`[lsp]`, global config).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LspConfig {
    /// Master switch for language servers. Projects cannot override `false`.
    pub enabled: bool,
    /// Allow language servers to run repository code (build scripts, proc macros,
    /// `cargo check`, and non-Rust servers).
    pub run_project_code: bool,
    /// Milliseconds to wait for diagnostics after an edit (capped at 5,000 when used).
    pub wait_ms: u64,
    /// Milliseconds to wait for late diagnostics at the end of a turn (capped at 30,000).
    pub final_wait_ms: u64,
    /// Seconds of inactivity before an idle language server is stopped.
    pub idle_stop_secs: u64,
    /// Per-language server definitions keyed by server name.
    pub servers: BTreeMap<String, LspServerConfig>,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            run_project_code: false,
            wait_ms: 800,
            final_wait_ms: 15_000,
            idle_stop_secs: 600,
            servers: BTreeMap::new(),
        }
    }
}

/// Validates a `[lsp.servers.<name>]` table.
pub(crate) fn validate_lsp_server(name: &str, cfg: &LspServerConfig) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("[lsp.servers]: server name must not be empty".to_string());
    }
    if cfg.command.is_empty() {
        if name != "rust" {
            return Err(format!("[lsp.servers.{name}]: command must not be empty"));
        }
    } else if cfg.command[0].trim().is_empty() {
        return Err(format!(
            "[lsp.servers.{name}]: command program must not be empty"
        ));
    }
    if cfg.extensions.is_empty() {
        if name != "rust" {
            return Err(format!(
                "[lsp.servers.{name}]: extensions must not be empty"
            ));
        }
    } else if cfg
        .extensions
        .iter()
        .any(|ext| ext.trim().trim_start_matches('.').is_empty())
    {
        return Err(format!(
            "[lsp.servers.{name}]: extensions must not contain empty entries"
        ));
    }
    Ok(())
}

/// Global MCP server configuration (`[mcp]`, global config only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpConfig {
    /// Named global MCP server definitions under `[mcp.servers.<name>]`.
    pub servers: BTreeMap<String, McpServerConfig>,
}

/// Per-plugin override settings under `[plugins.<id>]` (global config only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginSettings {
    pub enabled: bool,
    pub url: Option<String>,
    pub bearer_from: Option<ValueRef>,
}

/// Side chat configuration (`[side_chat]`, global config only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SideChatConfig {
    /// Optional model override for side chat questions.
    pub model: Option<String>,
}

/// Background task queue scheduling configuration (`[queue]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueConfig {
    /// Maximum number of unattended tasks running simultaneously.
    pub max_concurrent: usize,
    /// Maximum number of unattended tasks running simultaneously on one backend.
    pub max_per_backend: usize,
    /// Emit native OS desktop notifications on `done`, `failed`, and `parked`.
    pub notifications_enabled: bool,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 2,
            max_per_backend: 1,
            notifications_enabled: true,
        }
    }
}

/// Cross-agent diff review configuration (`[review]`, global config only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewConfig {
    /// Preferred reviewer backend when `RequestCrossReview` omits an explicit choice.
    pub default_reviewer: Option<BackendKind>,
    /// Block `ApplyWorktreeHunks` unless a completed cross-review exists with no Critical findings.
    pub require_pre_merge_review: bool,
}

/// Top-level Zeal configuration loaded from `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZealConfig {
    pub daemon: DaemonConfig,
    pub logging: LoggingConfig,
    pub permissions: PermissionsConfig,
    pub llm: LlmConfig,
    pub codex: CodexSettings,
    pub acp: AcpSettings,
    pub checkpoints: CheckpointConfig,
    pub sandbox: SandboxSettings,
    pub routing: RoutingConfig,
    pub repo_map: RepoMapConfig,
    pub lsp: LspConfig,
    pub context: ContextConfig,
    pub memory: MemoryConfig,
    pub mcp: McpConfig,
    pub plugins: BTreeMap<String, PluginSettings>,
    pub side_chat: SideChatConfig,
    pub queue: QueueConfig,
    pub review: ReviewConfig,
}

impl ZealConfig {
    /// Loads configuration from `path`, returning `ZealConfig::default()` if
    /// the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, CoreError> {
        let raw = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(CoreError::Io {
                    path: Some(path.to_path_buf()),
                    source,
                });
            }
        };

        let cfg: Self = toml::from_str(&raw).map_err(|err| CoreError::ConfigParse {
            path: path.to_path_buf(),
            reason: zeal_mcp::config::describe_toml_error(&raw, err.message(), err.span()),
        })?;
        for (name, server) in &cfg.lsp.servers {
            if let Err(reason) = validate_lsp_server(name, server) {
                return Err(CoreError::InvalidData(format!(
                    "{}: {reason}",
                    path.display()
                )));
            }
        }
        if let Err(reason) =
            crate::permissions::validate_mcp_denylist(&cfg.permissions.mcp_denylist)
        {
            return Err(CoreError::InvalidData(format!(
                "{}: [permissions] {reason}",
                path.display()
            )));
        }
        for (name, server) in &cfg.mcp.servers {
            if let Err(reason) = zeal_mcp::config::validate(name, server, Origin::Global) {
                return Err(CoreError::InvalidData(format!(
                    "{}: {reason}",
                    path.display()
                )));
            }
        }
        Ok(cfg)
    }
}
