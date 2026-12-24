use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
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
    /// Enforcement mode for PTY shells and external CLI subprocesses.
    pub mode: SandboxMode,
    /// Whether sandboxed subprocesses may access the network (Unix Seatbelt/bwrap).
    pub allow_network: bool,
    /// Optional per-job memory limit in MiB.
    pub max_memory_mb: Option<u64>,
    /// Optional per-job active process count limit (Windows Job Objects).
    pub max_processes: Option<u32>,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            mode: SandboxMode::WorkspaceWrite,
            allow_network: true,
            max_memory_mb: None,
            max_processes: Some(64),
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

        toml::from_str(&raw).map_err(|source| CoreError::ConfigParse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })
    }
}
