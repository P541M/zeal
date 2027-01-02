use crate::CoreError;
use crate::permissions::redact_secrets;
use crate::providers::ProviderId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use zeal_browser::url_policy::parse_page_url;
use zeal_mcp::{McpServerConfig, Origin, ValueRef};
pub use zeal_protocol::SetupStatus;
use zeal_protocol::{AutonomyMode, BackendKind, SandboxMode};
use zeal_sandbox::net_policy::HostPattern;

/// Default daemon idle shutdown timeout in seconds (5 minutes).
pub const DEFAULT_IDLE_SHUTDOWN_SECS: u64 = 300;

/// Daemon lifecycle configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonConfig {
    /// Seconds of inactivity with no attached clients before the daemon shuts
    /// down automatically. `None` or zero disables idle shutdown. Defaults to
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
    /// Whether the user has completed the one-time safety acknowledgment for
    /// switching into `AutoWorkspace` mode.
    pub auto_mode_acknowledged: bool,
    /// Command prefixes auto-allowed in `AutoWorkspace` mode (unless chained/redirected
    /// or matching `shell_denylist`).
    pub shell_allowlist: Vec<String>,
    /// Command patterns always denied by the broker across modes.
    pub shell_denylist: Vec<String>,
    /// Additional protected path globs (filename or relative path suffix patterns)
    /// that must never be auto-approved.
    pub extra_protected_globs: Vec<String>,
    /// MCP tool patterns auto-allowed in `AutoWorkspace` and `Yolo` modes (never applies
    /// to `project-` servers). For external agents it applies in `Yolo` mode only.
    pub mcp_allowlist: Vec<String>,
    /// MCP tool patterns always denied across all modes and mentions.
    pub mcp_denylist: Vec<String>,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        Self {
            default_mode: AutonomyMode::Supervised,
            auto_mode_acknowledged: false,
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
            default_model: "claude-sonnet-4-6".to_string(),
            max_tokens: 8192,
            max_steps: 25,
            prompt_caching: true,
            anthropic_base_url: None,
            openai_base_url: None,
            gemini_base_url: None,
        }
    }
}

/// Optional configuration for the Claude Code CLI adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeSettings {
    /// Path or binary name for `claude` (defaults to `"claude"` on PATH).
    // No `extra_args`: Claude Code flags could switch off the permission prompts (D6).
    pub binary: Option<String>,
}

/// Optional configuration for the Codex CLI adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexSettings {
    /// Path or binary name for `codex` (defaults to `"codex"` on PATH).
    pub binary: Option<String>,
    /// Extra CLI arguments appended after `app-server`. Turns fail on any that
    /// `zeal_agents::codex::check_extra_args` refuses (D6).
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
    /// The only hosts that sandboxed processes may reach, as `host[:port]` or `*.host`.
    /// Empty: no limit. Refused where the system cannot enforce it.
    pub network_allowlist: Vec<String>,
    /// Linux system call filter. Absent: on where possible; `true`: refused where not.
    pub syscall_filter: Option<bool>,
    /// Runs sandboxed processes in a Windows AppContainer (experimental;
    /// combinations with external agents are unverified).
    pub app_container: bool,
    /// Folders that the container may read, such as toolchains.
    pub app_container_read_roots: Vec<PathBuf>,
}

impl SandboxSettings {
    /// The entries of `network_allowlist`, or why the first unreadable one is that.
    pub(crate) fn allowlist(&self) -> Result<Vec<HostPattern>, String> {
        self.network_allowlist
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                entry.parse::<HostPattern>().map_err(|_| {
                    format!(
                        "network_allowlist: entry {} ('{}') is not a host or host:port",
                        index + 1,
                        without_secrets(entry)
                    )
                })
            })
            .collect()
    }

    fn validate(&self) -> Result<(), String> {
        self.allowlist()?;
        if self.max_processes == Some(0) {
            return Err(
                "sandbox.max_processes must be greater than zero (omit it for no limit)"
                    .to_string(),
            );
        }
        if self.max_memory_mb == Some(0) {
            return Err(
                "sandbox.max_memory_mb must be greater than zero (omit it for no limit)"
                    .to_string(),
            );
        }
        // With the sandbox off, nothing would enforce these.
        let limits = [
            ("network_allowlist", !self.network_allowlist.is_empty()),
            ("syscall_filter = true", self.syscall_filter == Some(true)),
            ("app_container", self.app_container),
        ];
        match limits.iter().find(|(_, set)| *set) {
            Some((name, _)) if self.mode == SandboxMode::Off => {
                Err(format!("{name} cannot be enforced with mode = \"off\""))
            }
            _ => Ok(()),
        }
    }
}

/// What of an unreadable host entry can be shown: not the user name, path or query of a
/// URL, which can hold a token.
fn without_secrets(entry: &str) -> String {
    let (scheme, rest) = match entry.find("://") {
        Some(at) => entry.split_at(at + 3),
        None => ("", entry),
    };
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let cut = if host.len() < rest.len() { "…" } else { "" };
    let shown: String = format!("{scheme}{host}{cut}").chars().take(100).collect();
    redact_secrets(&shown)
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
            network_allowlist: Vec::new(),
            syscall_filter: None,
            app_container: false,
            app_container_read_roots: Vec::new(),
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
    /// Deliberately chosen default backend for newly created sessions.
    /// `None` preserves the engine default (`claude`).
    pub default_backend: Option<BackendKind>,
    /// Ordered list of backends tried when resolving an available backend.
    pub fallback_order: Vec<BackendKind>,
    /// Default cooldown duration in seconds when a rate-limit event omits `reset_at_unix`.
    pub default_cooldown_secs: u64,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            default_backend: None,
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
    /// What the Review tab shows first.
    pub comparison: ReviewComparison,
    /// Full ref that branches are compared against. Absent: the repository's default branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Overrides of the two settings above, keyed by project folder.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, ReviewDefaults>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewComparison {
    /// Uncommitted changes.
    #[default]
    WorkingTree,
    /// Committed changes of a branch against its base.
    Branch,
}

/// The Review defaults of one project. An absent field takes the value of `[review]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewDefaults {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison: Option<ReviewComparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl ReviewConfig {
    fn validate(&self) -> Result<(), String> {
        let projects = self.projects.values().map(|project| &project.base);
        for base in std::iter::once(&self.base).chain(projects).flatten() {
            let full_ref = base.starts_with("refs/heads/") || base.starts_with("refs/remotes/");
            if !full_ref || base.chars().any(char::is_control) {
                return Err("base must start with refs/heads/ or refs/remotes/".to_string());
            }
        }
        Ok(())
    }
}

/// Look of the graphical client (`[appearance]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    /// `dark`, `light`, or `system`.
    pub theme_mode: String,
    /// `default`, `catppuccin`, `everforest`, `gruvbox_material`, `one_pro`,
    /// `tokyo_night`, `nord`, `rose_pine`, or `solarized`.
    pub theme_preset: String,
    /// `solid` or `frosted`.
    pub surface_style: String,
    /// Window background opacity percentage (`35..=100`).
    pub window_opacity: u8,
    /// `#rrggbb`, or empty for the accent color of the theme.
    pub accent_color: String,
    /// `geist`, `inter`, `ibm_plex_sans`, or `system`.
    pub ui_font: String,
    /// `geist_mono`, `jetbrains_mono`, `commit_mono`, `ibm_plex_mono`, or `system`.
    pub mono_font: String,
    pub ui_font_size: u16,
    pub mono_font_size: u16,
    /// `comfortable` or `compact`.
    pub density: String,
    pub reduced_motion: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme_mode: "dark".to_string(),
            theme_preset: "default".to_string(),
            surface_style: "solid".to_string(),
            window_opacity: 100,
            accent_color: String::new(),
            ui_font: "geist".to_string(),
            mono_font: "geist_mono".to_string(),
            ui_font_size: 14,
            mono_font_size: 13,
            density: "comfortable".to_string(),
            reduced_motion: false,
        }
    }
}

impl AppearanceConfig {
    fn validate(&self) -> Result<(), String> {
        let one_of = |key: &str, value: &str, allowed: &[&str]| {
            if allowed.contains(&value) {
                return Ok(());
            }
            Err(format!("{key} must be one of: {}", allowed.join(", ")))
        };
        one_of("theme_mode", &self.theme_mode, &["dark", "light", "system"])?;
        one_of(
            "theme_preset",
            &self.theme_preset,
            &[
                "default",
                "catppuccin",
                "everforest",
                "gruvbox_material",
                "one_pro",
                "tokyo_night",
                "nord",
                "rose_pine",
                "solarized",
            ],
        )?;
        one_of("surface_style", &self.surface_style, &["solid", "frosted"])?;
        if !(35..=100).contains(&self.window_opacity) {
            return Err("window_opacity must be between 35 and 100".to_string());
        }
        one_of(
            "ui_font",
            &self.ui_font,
            &["geist", "inter", "ibm_plex_sans", "system"],
        )?;
        one_of(
            "mono_font",
            &self.mono_font,
            &[
                "geist_mono",
                "jetbrains_mono",
                "commit_mono",
                "ibm_plex_mono",
                "system",
            ],
        )?;
        one_of("density", &self.density, &["comfortable", "compact"])?;
        let is_color = self
            .accent_color
            .strip_prefix('#')
            .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        if !self.accent_color.is_empty() && !is_color {
            return Err("accent_color must be empty or have the form #rrggbb".to_string());
        }
        for (key, size) in [
            ("ui_font_size", self.ui_font_size),
            ("mono_font_size", self.mono_font_size),
        ] {
            if !(8..=32).contains(&size) {
                return Err(format!("{key} must be between 8 and 32"));
            }
        }
        Ok(())
    }
}

/// Which events show a desktop notification (`[notifications]`, global
/// config only). `[queue] notifications_enabled = false` turns all of them off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationConfig {
    pub task_completed: bool,
    pub task_failed: bool,
    pub approval_required: bool,
    /// When `true`, suppress desktop alerts while an authenticated Zeal window is focused.
    pub only_when_unfocused: bool,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            task_completed: true,
            task_failed: true,
            approval_required: true,
            only_when_unfocused: false,
        }
    }
}

/// Cursor shape inside the embedded desktop terminal (`[terminal] cursor_style`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorStyle {
    #[default]
    Block,
    Bar,
    Underline,
}

impl TerminalCursorStyle {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Bar => "bar",
            Self::Underline => "underline",
        }
    }
}

/// Embedded terminal preferences (`[terminal]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    /// Preferred trusted shell ID or resolved path for new terminal sessions.
    /// `None` preserves the platform default (`COMSPEC`/`cmd.exe` on Windows, `$SHELL`/`/bin/sh` on Unix).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Terminal font size override in logical px (`8..=32`). `None` follows `[appearance] mono_font_size`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_size: Option<u16>,
    /// Cursor shape inside the embedded terminal (`block`, `bar`, `underline`).
    pub cursor_style: TerminalCursorStyle,
    /// Maximum scrollback lines retained per terminal session (`100..=50_000`).
    pub scrollback_lines: usize,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            shell: None,
            font_size: None,
            cursor_style: TerminalCursorStyle::Block,
            scrollback_lines: 1000,
        }
    }
}

impl TerminalConfig {
    fn validate(&self) -> Result<(), String> {
        if let Some(shell) = self.shell.as_deref() {
            let trimmed = shell.trim();
            if trimmed.is_empty() {
                return Err("shell must not be empty; omit it for the system default".to_string());
            }
            if trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
                return Err(
                    "shell must be a valid shell id or path without control characters".to_string(),
                );
            }
        }
        if let Some(size) = self.font_size
            && !(8..=32).contains(&size)
        {
            return Err("font_size must be between 8 and 32".to_string());
        }
        if !(100..=50_000).contains(&self.scrollback_lines) {
            return Err("scrollback_lines must be between 100 and 50000".to_string());
        }
        Ok(())
    }
}

/// Which key submits a prompt in the desktop composer and side chat (`[desktop] send_shortcut`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendShortcut {
    /// `Enter` sends; `Shift+Enter` inserts a newline.
    #[default]
    Enter,
    /// `Ctrl+Enter` (`Cmd+Enter` on macOS) sends; `Enter` and `Shift+Enter` insert a newline.
    CtrlEnter,
}

impl SendShortcut {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::CtrlEnter => "ctrl_enter",
        }
    }
}

/// How chats are grouped in the desktop left sidebar (`[desktop] sidebar_grouping`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarGrouping {
    /// Group chats under their workspace/project folder.
    #[default]
    ByProject,
    /// Show one chronological list ordered by recent activity.
    RecentActivity,
}

impl SidebarGrouping {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ByProject => "by_project",
            Self::RecentActivity => "recent_activity",
        }
    }
}

/// What screen sharing and notification previews may show (`[privacy]`, global
/// config only). Secrets are redacted whatever these say.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    /// The desktop app masks emails, folder paths, and project and account names.
    /// Also makes notification text generic.
    pub mode: bool,
    /// Desktop notifications carry no prompt, tool, or error text.
    pub generic_notifications: bool,
}

/// How the desktop Files viewer and Review show text (`[files]`, global config
/// only). Display only: file contents and hunks are never changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesConfig {
    pub word_wrap: bool,
    pub line_numbers: bool,
    /// Columns between tab stops, 1 to 16.
    pub tab_width: u8,
    /// Review opens the diffs of changed files when it first lists them.
    pub expand_diffs: bool,
}

impl Default for FilesConfig {
    fn default() -> Self {
        Self {
            word_wrap: false,
            line_numbers: true,
            tab_width: 4,
            expand_diffs: false,
        }
    }
}

impl FilesConfig {
    fn validate(&self) -> Result<(), String> {
        if (1..=16).contains(&self.tab_width) {
            Ok(())
        } else {
            Err("tab_width must be 1 to 16".to_string())
        }
    }
}

/// Keyboard shortcuts of the graphical client (`[keybindings]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindingsConfig {
    /// `standard`, `vim`, or `emacs`; see the README for the keys.
    pub preset: String,
    /// Shortcuts by action name, such as `palette = "ctrl+shift+p"`, which replace those of
    /// the preset.
    pub bindings: BTreeMap<String, String>,
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            preset: "standard".to_string(),
            bindings: BTreeMap::new(),
        }
    }
}

impl KeybindingsConfig {
    fn validate(&self) -> Result<(), String> {
        if !["standard", "vim", "emacs"].contains(&self.preset.as_str()) {
            return Err("preset must be one of: standard, vim, emacs".to_string());
        }
        for (action, keys) in &self.bindings {
            if keys.trim().is_empty() {
                return Err(format!("the shortcut of '{action}' must not be empty"));
            }
        }
        Ok(())
    }
}

/// Allowed `[tui] theme` preset names.
pub const TUI_THEMES: [&str; 6] = [
    "default",
    "ocean",
    "forest",
    "amber",
    "high_contrast",
    "monochrome",
];

/// Appearance and shortcut settings for the terminal UI (`[tui]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiConfig {
    /// Color preset for the TUI: `default`, `ocean`, `forest`, `amber`,
    /// `high_contrast`, or `monochrome`. Ignored when `NO_COLOR` is nonempty
    /// or `TERM=dumb`.
    pub theme: String,
    /// Custom TUI shortcuts keyed by action name (`help`, `sessions`,
    /// `model_mode`, `handoff`, `tool_tree`, `rewind`, `diff_review`, `queue`,
    /// `trust`, `settings`).
    pub shortcuts: BTreeMap<String, String>,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            theme: "default".to_string(),
            shortcuts: BTreeMap::new(),
        }
    }
}

impl TuiConfig {
    fn validate(&self) -> Result<(), String> {
        if !TUI_THEMES.contains(&self.theme.as_str()) {
            return Err(format!("theme must be one of: {}", TUI_THEMES.join(", ")));
        }
        for (action, keys) in &self.shortcuts {
            if keys.trim().is_empty() {
                return Err(format!("the shortcut of '{action}' must not be empty"));
            }
        }
        Ok(())
    }
}

/// Viewport preset for the managed browser (`[browser] viewport`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserViewport {
    #[default]
    Desktop,
    Mobile,
}

/// Where a web link that the user clicks opens (`[browser] open_links`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTarget {
    #[default]
    System,
    Embedded,
}

/// The search engine for text that is not an address (`[browser] search_provider`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchProvider {
    #[default]
    Google,
    #[serde(rename = "duckduckgo")]
    DuckDuckGo,
    Bing,
    Brave,
}

/// The page of a new browser tab unless `[browser] new_tab_url` names another one.
pub const DEFAULT_NEW_TAB_URL: &str = "https://www.google.com/";

/// Longest `[browser] new_tab_url`.
const MAX_NEW_TAB_URL: usize = 2048;

/// The normalized address of a web link that may be opened for the user: http or https
/// without credentials.
#[must_use]
pub fn web_link(text: &str) -> Option<String> {
    let page = parse_page_url(text).ok()?;
    (page.url.scheme() != "about").then(|| page.url.to_string())
}

/// Managed browser configuration (`[browser]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserSettings {
    pub enabled: bool,
    pub executable: Option<PathBuf>,
    pub viewport: BrowserViewport,
    pub headless: bool,
    pub ephemeral_profile: bool,
    pub allowed_origins: Vec<String>,
    pub blocked_origins: Vec<String>,
    pub attach_errors: bool,
    pub open_links: LinkTarget,
    pub search_provider: SearchProvider,
    pub new_tab_url: String,
    /// Zoom of every page, from 50 to 200.
    pub zoom_percent: u16,
    /// Keeps a local history of the pages of the managed browser. Off unless turned on.
    pub save_history: bool,
    /// Days until a history entry is deleted, from 1 to 365.
    pub history_retention_days: u16,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            executable: None,
            viewport: BrowserViewport::Desktop,
            headless: true,
            ephemeral_profile: false,
            allowed_origins: Vec::new(),
            blocked_origins: Vec::new(),
            attach_errors: true,
            open_links: LinkTarget::System,
            search_provider: SearchProvider::Google,
            new_tab_url: DEFAULT_NEW_TAB_URL.to_string(),
            zoom_percent: 100,
            save_history: false,
            history_retention_days: 30,
        }
    }
}

impl BrowserSettings {
    /// What makes the section unusable, without repeating a value.
    fn validate(&self) -> Result<(), String> {
        self.patterns()?;
        if self.new_tab_url.len() > MAX_NEW_TAB_URL || parse_page_url(&self.new_tab_url).is_err() {
            return Err("new_tab_url is not a web address".to_string());
        }
        if !(50..=200).contains(&self.zoom_percent) {
            return Err("zoom_percent must be between 50 and 200".to_string());
        }
        if !(1..=365).contains(&self.history_retention_days) {
            return Err("history_retention_days must be between 1 and 365".to_string());
        }
        Ok(())
    }

    /// The entries of `allowed_origins` and `blocked_origins`.
    pub(crate) fn patterns(&self) -> Result<(Vec<HostPattern>, Vec<HostPattern>), String> {
        let parse = |name: &str, entries: &[String]| {
            entries
                .iter()
                .enumerate()
                // The message names no value: an entry can hold a token.
                .map(|(index, entry)| {
                    entry.parse::<HostPattern>().map_err(|_| {
                        format!("{name}: entry {} is not a host or host:port", index + 1)
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        };
        Ok((
            parse("allowed_origins", &self.allowed_origins)?,
            parse("blocked_origins", &self.blocked_origins)?,
        ))
    }
}

/// Release channel for signed update checks (`[updates] channel`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Off,
    Stable,
}

/// Signed update check configuration (`[updates]`, global config only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    pub channel: UpdateChannel,
}

/// Desktop-only client preferences (`[desktop]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    /// First-run onboarding completion state. `None` means undecided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_status: Option<SetupStatus>,
    /// Key shortcut that sends a message in main and side composers.
    pub send_shortcut: SendShortcut,
    /// Render collapsed tool activity groups as a single compact line.
    pub compact_tool_summaries: bool,
    /// Close the right pane when its last tab is closed; otherwise stay open on its launcher.
    pub close_right_pane_on_last_tab: bool,
    /// How chats are organized in the left sidebar.
    pub sidebar_grouping: SidebarGrouping,
    /// Hide completed/idle chats in the sidebar while keeping pinned, active, running,
    /// failed, and approval-waiting chats reachable.
    pub hide_completed_chats: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            setup_status: None,
            send_shortcut: SendShortcut::Enter,
            compact_tool_summaries: false,
            close_right_pane_on_last_tab: true,
            sidebar_grouping: SidebarGrouping::ByProject,
            hide_completed_chats: false,
        }
    }
}

/// Non-secret metadata and repository write grants for a configured GitHub
/// review/PR account. Secrets are stored strictly in the OS keychain outside
/// named MCP credentials and LLM provider API keys.
///
/// Stored globally only; project `.zeal/config.toml` cannot supply hosts,
/// credentials, or write grants.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubAccountConfig {
    pub account_id: String,
    pub label: String,
    pub read_login: Option<String>,
    pub read_verified_at_unix: Option<i64>,
    pub write_login: Option<String>,
    pub write_verified_at_unix: Option<i64>,
    pub write_repos: Vec<String>,
    pub identity_matched: bool,
    pub disconnected: bool,
    pub last_error: Option<String>,
}

/// Limits for inline tool output previews, retained detail storage, and pagination
/// (`[tool_output]`, global config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolOutputConfig {
    /// Default number of output lines shown inline when a tool call is expanded (`2..=50`).
    pub inline_preview_lines: usize,
    /// Maximum bytes emitted inline in session events per tool call (`512..=16_384`).
    pub inline_event_bytes: usize,
    /// Maximum bytes retained per tool call in SQLite for on-demand paging (`4_096..=262_144`).
    pub max_retained_bytes: usize,
    /// Default bytes returned per `GetToolCallOutput` page (`1_024..=65_536`).
    pub page_bytes: usize,
}

impl Default for ToolOutputConfig {
    fn default() -> Self {
        Self {
            inline_preview_lines: 8,
            inline_event_bytes: 4_096,
            max_retained_bytes: 65_536,
            page_bytes: 16_384,
        }
    }
}

impl ToolOutputConfig {
    fn validate(&self) -> Result<(), String> {
        if !(2..=50).contains(&self.inline_preview_lines) {
            return Err("inline_preview_lines must be between 2 and 50".to_string());
        }
        if !(512..=16_384).contains(&self.inline_event_bytes) {
            return Err("inline_event_bytes must be between 512 and 16384".to_string());
        }
        if !(4_096..=262_144).contains(&self.max_retained_bytes) {
            return Err("max_retained_bytes must be between 4096 and 262144".to_string());
        }
        if !(1_024..=65_536).contains(&self.page_bytes) {
            return Err("page_bytes must be between 1024 and 65536".to_string());
        }
        if self.inline_event_bytes > self.max_retained_bytes {
            return Err("inline_event_bytes must not exceed max_retained_bytes".to_string());
        }
        Ok(())
    }
}

/// `[providers]` of the user's own `config.toml`. Project files cannot set it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvidersConfig {
    pub disabled: Vec<ProviderId>,
}

impl ProvidersConfig {
    #[must_use]
    pub fn is_enabled(&self, id: &ProviderId) -> bool {
        !self.disabled.contains(id)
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
    pub claude: ClaudeSettings,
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
    pub appearance: AppearanceConfig,
    pub desktop: DesktopConfig,
    pub notifications: NotificationConfig,
    pub privacy: PrivacyConfig,
    pub files: FilesConfig,
    pub terminal: TerminalConfig,
    pub keybindings: KeybindingsConfig,
    pub tui: TuiConfig,
    pub browser: BrowserSettings,
    pub updates: UpdateSettings,
    pub tool_output: ToolOutputConfig,
    pub worktrees: WorktreeConfig,
    pub providers: ProvidersConfig,
    pub accounts: AccountsConfig,
}

/// Named external CLI accounts (`[accounts.claude]` and `[accounts.codex]`, global config only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountsConfig {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub claude: BTreeMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub codex: BTreeMap<String, PathBuf>,
}

impl AccountsConfig {
    /// Returns the named account map for `backend` (`Claude` or `Codex`).
    #[must_use]
    pub fn for_backend(&self, backend: BackendKind) -> Option<&BTreeMap<String, PathBuf>> {
        match backend {
            BackendKind::Claude => Some(&self.claude),
            BackendKind::Codex => Some(&self.codex),
            _ => None,
        }
    }

    /// Looks up the configured folder for a named account.
    #[must_use]
    pub fn dir_for_name(&self, backend: BackendKind, name: &str) -> Option<&Path> {
        self.for_backend(backend)?.get(name).map(PathBuf::as_path)
    }

    /// Looks up the display name for a configured account folder string.
    #[must_use]
    pub fn name_for_dir(&self, backend: BackendKind, dir: &str) -> Option<&str> {
        self.for_backend(backend)?
            .iter()
            .find(|(_, path)| path.to_string_lossy() == dir)
            .map(|(name, _)| name.as_str())
    }

    /// Returns `true` if `dir` is listed as a configured account for `backend`.
    #[must_use]
    pub fn contains_dir(&self, backend: BackendKind, dir: &str) -> bool {
        self.name_for_dir(backend, dir).is_some()
    }

    /// Iterates over all configured `(backend, name, dir)` entries.
    pub fn all_entries(&self) -> impl Iterator<Item = (BackendKind, &str, &Path)> {
        self.claude
            .iter()
            .map(|(name, dir)| (BackendKind::Claude, name.as_str(), dir.as_path()))
            .chain(
                self.codex
                    .iter()
                    .map(|(name, dir)| (BackendKind::Codex, name.as_str(), dir.as_path())),
            )
    }

    /// Checks only the syntactic form of account names and paths.
    ///
    /// Disk checks (links, nesting, workspace overlap) happen on save and before each run,
    /// so an unplugged drive cannot invalidate the whole settings file.
    fn validate(&self) -> Result<(), String> {
        let mut seen_dirs = std::collections::HashSet::new();
        for (backend_label, map) in [("claude", &self.claude), ("codex", &self.codex)] {
            for (name, dir) in map {
                validate_account_name(name)
                    .map_err(|reason| format!("{backend_label}.{name}: {reason}"))?;
                check_root_form(dir)
                    .map_err(|reason| format!("{backend_label}.{name}: {reason}"))?;
                let key = if cfg!(windows) {
                    dir.to_string_lossy().to_ascii_lowercase()
                } else {
                    dir.to_string_lossy().into_owned()
                };
                if !seen_dirs.insert(key) {
                    return Err(format!("{backend_label}.{name}: duplicate account folder"));
                }
            }
        }
        Ok(())
    }
}

/// Validates a named CLI account's display label.
pub(crate) fn validate_account_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("account name must not be empty".to_string());
    }
    if name.trim() != name {
        return Err("account name must not have leading or trailing whitespace".to_string());
    }
    if name.chars().count() > 64 {
        return Err("account name must be at most 64 characters".to_string());
    }
    if name.chars().any(char::is_control) {
        return Err("account name must not contain control characters".to_string());
    }
    if name.eq_ignore_ascii_case("default") {
        return Err("account name 'default' is reserved".to_string());
    }
    // `/login codex <account> device` reads a last word "device" as the sign-in method.
    if name
        .split_whitespace()
        .next_back()
        .is_some_and(|word| word.eq_ignore_ascii_case("device"))
    {
        return Err("account name must not end with the word 'device'".to_string());
    }
    Ok(())
}

/// Where new Git worktrees are made (`[worktrees]`, global config only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeConfig {
    /// Folder for the worktrees of all repositories. Without it, they are made in
    /// `.zeal/worktrees` of their repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
}

impl WorktreeConfig {
    /// Checks the form of the path only. A drive that is unplugged must not make the whole
    /// settings file invalid. What is on disk is checked before the folder is used.
    fn validate(&self) -> Result<(), String> {
        self.root.as_deref().map_or(Ok(()), check_root_form)
    }
}

/// The form of a worktree folder, as written and again as resolved.
pub(crate) fn check_root_form(root: &Path) -> Result<(), String> {
    let text = root.to_string_lossy();
    if text.chars().any(char::is_control) {
        return Err("root must not contain control characters".to_string());
    }
    if text.starts_with(r"\\") || text.starts_with("//") {
        return Err("root must not be a network or device path".to_string());
    }
    if !root.is_absolute() {
        return Err("root must be an absolute path".to_string());
    }
    if root
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return Err("root must not contain '..'".to_string());
    }
    if root.parent().is_none() {
        return Err("root must be a folder, not a whole drive or file system".to_string());
    }
    Ok(())
}

impl ZealConfig {
    /// Trimmed `[claude] binary` or `[codex] binary`, if set to a non-empty value.
    #[must_use]
    pub fn custom_cli_binary(&self, backend: BackendKind) -> Option<&str> {
        let raw = match backend {
            BackendKind::Claude => self.claude.binary.as_deref(),
            BackendKind::Codex => self.codex.binary.as_deref(),
            _ => None,
        };
        raw.map(str::trim).filter(|s| !s.is_empty())
    }

    /// Configured CLI binary name or path for `Claude` or `Codex`, falling back to
    /// its default executable name.
    #[must_use]
    pub fn cli_binary(&self, backend: BackendKind) -> Option<&str> {
        match backend {
            BackendKind::Claude => Some(self.custom_cli_binary(backend).unwrap_or("claude")),
            BackendKind::Codex => Some(self.custom_cli_binary(backend).unwrap_or("codex")),
            _ => None,
        }
    }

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

        Self::parse(path, &raw)
    }

    /// Parses and checks the text of the configuration file at `path`, which is only used
    /// in messages. Errors never repeat a value of the text.
    pub fn parse(path: &Path, raw: &str) -> Result<Self, CoreError> {
        let cfg: Self = toml::from_str(raw).map_err(|err| CoreError::ConfigParse {
            path: path.to_path_buf(),
            reason: zeal_mcp::config::describe_toml_error(raw, err.message(), err.span()),
        })?;
        cfg.validate().map_err(|reason| CoreError::ConfigParse {
            path: path.to_path_buf(),
            reason,
        })?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<(), String> {
        for (name, server) in &self.lsp.servers {
            validate_lsp_server(name, server)?;
        }
        let section = |name: &'static str| move |reason| format!("[{name}] {reason}");
        crate::permissions::validate_mcp_denylist(&self.permissions.mcp_denylist)
            .map_err(section("permissions"))?;
        for (name, server) in &self.mcp.servers {
            zeal_mcp::config::validate(name, server, Origin::Global)?;
        }
        self.browser.validate().map_err(section("browser"))?;
        self.sandbox.validate().map_err(section("sandbox"))?;
        self.appearance.validate().map_err(section("appearance"))?;
        self.keybindings
            .validate()
            .map_err(section("keybindings"))?;
        self.tui.validate().map_err(section("tui"))?;
        self.files.validate().map_err(section("files"))?;
        self.terminal.validate().map_err(section("terminal"))?;
        self.worktrees.validate().map_err(section("worktrees"))?;
        self.accounts.validate().map_err(section("accounts"))?;
        self.review.validate().map_err(section("review"))?;
        self.tool_output.validate().map_err(section("tool_output"))
    }
}

/// The configuration that all parts of a running engine share.
///
/// A turn, task, or decision takes one [`Self::current`] and uses it to its end, so a
/// reload never mixes old and new values.
#[derive(Debug, Clone, Default)]
pub struct LiveConfig(Arc<RwLock<Arc<ZealConfig>>>);

impl LiveConfig {
    #[must_use]
    pub fn new(config: ZealConfig) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(config))))
    }

    #[must_use]
    pub fn current(&self) -> Arc<ZealConfig> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn replace(&self, config: ZealConfig) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(config);
    }

    pub(crate) fn update(&self, change: impl FnOnce(&mut ZealConfig)) {
        let mut slot = self.0.write().unwrap_or_else(PoisonError::into_inner);
        change(Arc::make_mut(&mut slot));
    }
}

impl From<ZealConfig> for LiveConfig {
    fn from(config: ZealConfig) -> Self {
        Self::new(config)
    }
}

/// Updates `[desktop] setup_status` in `raw`, preserving unrelated sections,
/// comments, key ordering, and CRLF/LF line endings.
///
/// Validates the resulting document against [`ZealConfig::parse`] before returning.
pub fn set_setup_status_toml(raw: &str, status: SetupStatus) -> Result<String, String> {
    let val = match status {
        SetupStatus::Dismissed => "dismissed",
        SetupStatus::Complete => "complete",
    };
    let updated = upsert_toml_string_key(raw, "desktop", "setup_status", val)?;
    ZealConfig::parse(Path::new("config.toml"), &updated).map_err(|err| err.to_string())?;
    Ok(updated)
}

/// Updates `[routing] default_backend` (and optionally `[llm] default_model` or
/// `[acp] default_agent`) in `raw`, preserving unrelated sections, comments,
/// key ordering, and CRLF/LF line endings.
///
/// Validates the resulting document against [`ZealConfig::parse`] before returning.
pub fn set_default_backend_toml(
    raw: &str,
    backend: BackendKind,
    default_model: Option<&str>,
    default_acp_agent: Option<&str>,
) -> Result<String, String> {
    let mut updated = upsert_toml_string_key(raw, "routing", "default_backend", backend.as_str())?;
    if backend == BackendKind::Native
        && let Some(model) = default_model.map(str::trim).filter(|s| !s.is_empty())
    {
        updated = upsert_toml_string_key(&updated, "llm", "default_model", model)?;
    }
    if let Some(agent) = default_acp_agent.map(str::trim).filter(|s| !s.is_empty()) {
        updated = upsert_toml_string_key(&updated, "acp", "default_agent", agent)?;
    }
    ZealConfig::parse(Path::new("config.toml"), &updated).map_err(|err| err.to_string())?;
    Ok(updated)
}

/// Updates `[tui] theme` in `raw`, preserving unrelated sections, comments,
/// key ordering, and CRLF/LF line endings.
///
/// Validates both the theme name and the resulting document against [`ZealConfig::parse`].
pub fn set_tui_theme_toml(raw: &str, theme: &str) -> Result<String, String> {
    if !TUI_THEMES.contains(&theme) {
        return Err(format!("theme must be one of: {}", TUI_THEMES.join(", ")));
    }
    let updated = upsert_toml_string_key(raw, "tui", "theme", theme)?;
    ZealConfig::parse(Path::new("config.toml"), &updated).map_err(|err| err.to_string())?;
    Ok(updated)
}

/// Clears all entries in `[tui.shortcuts]` while preserving unrelated sections
/// (including `[tui] theme` and desktop `[keybindings.bindings]`), comments,
/// and CRLF/LF line endings.
pub fn reset_tui_shortcuts_toml(raw: &str) -> Result<String, String> {
    let before: toml::Table = toml::from_str(raw)
        .map_err(|_| "config.toml has syntax errors; edit it in Settings -> Config".to_string())?;
    let mut lines = split_toml_lines(raw);
    let mut current_table = String::new();
    let mut section_start: Option<usize> = None;
    let mut section_end: Option<usize> = None;
    let mut multiline_delim: Option<&'static str> = None;
    let mut bracket_depth: i32 = 0;
    let mut brace_depth: i32 = 0;
    let mut found_header = false;

    for (idx, (line, _)) in lines.iter().enumerate() {
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            continue;
        }
        if bracket_depth > 0 || brace_depth > 0 {
            let (bd, cd, md) = scan_toml_nesting(line, bracket_depth, brace_depth);
            bracket_depth = bd;
            brace_depth = cd;
            multiline_delim = md;
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            let header = strip_toml_comment(trimmed);
            let is_array = header.starts_with("[[");
            let name = if is_array {
                header.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"))
            } else {
                header.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            }
            .ok_or_else(|| "complex TOML header near [tui.shortcuts]".to_string())?;
            let normalized = name.split('.').map(str::trim).collect::<Vec<_>>().join(".");
            if is_array && normalized == "tui.shortcuts" {
                return Err(
                    "[tui.shortcuts] is an array of tables; edit config.toml directly".to_string(),
                );
            }
            if section_start.is_some() && section_end.is_none() {
                section_end = Some(idx);
            }
            current_table = normalized;
            if current_table == "tui.shortcuts" {
                if found_header {
                    return Err(
                        "duplicate [tui.shortcuts] header; edit config.toml directly".to_string(),
                    );
                }
                found_header = true;
                section_start = Some(idx);
            }
            continue;
        }

        let Some((lhs, rhs)) = line.split_once('=') else {
            return Err("unrecognized line in config.toml; edit it directly".to_string());
        };
        let lhs_trimmed = lhs.trim();
        if (current_table.is_empty()
            && (lhs_trimmed == "tui.shortcuts"
                || lhs_trimmed.starts_with("tui.shortcuts.")
                || lhs_trimmed == "tui"))
            || (current_table == "tui"
                && (lhs_trimmed == "shortcuts" || lhs_trimmed.starts_with("shortcuts.")))
        {
            return Err(
                "[tui.shortcuts] uses inline or dotted keys; edit config.toml directly".to_string(),
            );
        }

        let (bd, cd, md) = scan_toml_nesting(rhs, 0, 0);
        bracket_depth = bd;
        brace_depth = cd;
        multiline_delim = md;
    }

    if let Some(mut start) = section_start {
        let mut end = section_end.unwrap_or(lines.len());
        if end == lines.len() {
            while start > 0 && lines[start - 1].0.trim().is_empty() {
                start -= 1;
            }
        } else {
            while end > start + 1 && lines[end - 1].0.trim().is_empty() {
                end -= 1;
            }
            if end < lines.len() && start > 0 && !lines[start - 1].0.trim().is_empty() {
                // Keep a single blank line separator before the next section header.
                let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
                lines.drain(start..end);
                lines.insert(start, (String::new(), nl.to_string()));
            } else {
                lines.drain(start..end);
            }
        }
        if section_end.is_none() {
            lines.drain(start..end);
        }
    } else if before
        .get("tui")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| t.contains_key("shortcuts"))
    {
        return Err(
            "[tui.shortcuts] uses inline or dotted keys; edit config.toml directly".to_string(),
        );
    }

    let mut output = String::new();
    for (content, ending) in lines {
        output.push_str(&content);
        output.push_str(&ending);
    }

    let after: toml::Table = toml::from_str(&output)
        .map_err(|_| "generated config.toml failed validation; edit it directly".to_string())?;
    let mut expected = before;
    if let Some(toml::Value::Table(tui)) = expected.get_mut("tui") {
        tui.remove("shortcuts");
    }
    if after != expected {
        return Err("refused to apply ambiguous edit to [tui.shortcuts]".to_string());
    }
    ZealConfig::parse(Path::new("config.toml"), &output).map_err(|err| err.to_string())?;
    Ok(output)
}

/// Resets `[tui] theme` to `"default"` (when present or non-default) and clears
/// `[tui.shortcuts]`, preserving all unrelated sections including desktop
/// `[keybindings.bindings]`, comments, and CRLF/LF line endings.
pub fn reset_tui_defaults_toml(raw: &str) -> Result<String, String> {
    let mut updated = reset_tui_shortcuts_toml(raw)?;
    let table: toml::Table = toml::from_str(&updated)
        .map_err(|_| "config.toml has syntax errors; edit it in Settings -> Config".to_string())?;
    let has_theme_key = table
        .get("tui")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| t.contains_key("theme"));
    if has_theme_key {
        updated = upsert_toml_string_key(&updated, "tui", "theme", "default")?;
    }
    ZealConfig::parse(Path::new("config.toml"), &updated).map_err(|err| err.to_string())?;
    Ok(updated)
}

/// Turns one provider on or off in `[providers] disabled`, keeping the other entries.
///
/// Returns `raw` unchanged when the provider already is in that state.
pub fn set_provider_enabled_toml(
    raw: &str,
    id: &ProviderId,
    enabled: bool,
) -> Result<String, String> {
    let mut disabled = ZealConfig::parse(Path::new("config.toml"), raw)
        .map_err(|err| err.to_string())?
        .providers
        .disabled;
    if disabled.contains(id) != enabled {
        return Ok(raw.to_string());
    }
    disabled.retain(|other| other != id);
    if !enabled {
        disabled.push(id.clone());
    }
    let mut names: Vec<String> = disabled.iter().map(ToString::to_string).collect();
    names.sort();
    names.dedup();
    let value = toml::Value::Array(names.into_iter().map(toml::Value::String).collect());
    let updated = upsert_toml_key(raw, "providers", "disabled", value)?;
    ZealConfig::parse(Path::new("config.toml"), &updated).map_err(|err| err.to_string())?;
    Ok(updated)
}

/// The folder of a new account: `typed` with a leading `~` resolved, or
/// `~/.claude-<name>` / `~/.codex-<name>` when nothing is typed.
#[must_use]
pub fn account_folder(backend: BackendKind, name: &str, typed: &str) -> Option<PathBuf> {
    let typed = typed.trim();
    if typed.is_empty() {
        let prefix = if backend == BackendKind::Codex {
            ".codex"
        } else {
            ".claude"
        };
        let slug: String = name
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect();
        return Some(dirs::home_dir()?.join(format!("{prefix}-{slug}")));
    }
    match typed.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            Some(dirs::home_dir()?.join(rest.trim_start_matches(['/', '\\'])))
        }
        _ => Some(PathBuf::from(typed)),
    }
}

/// `raw` with a new named account. Never changes the folder of an existing name.
pub fn add_account_toml(
    raw: &str,
    backend: BackendKind,
    name: &str,
    typed_dir: &str,
) -> Result<String, String> {
    let name = name.trim();
    let config = ZealConfig::parse(Path::new("config.toml"), raw).map_err(|err| err.to_string())?;
    if config.accounts.dir_for_name(backend, name).is_some() {
        return Err(format!("an account named \"{name}\" already exists"));
    }
    let dir = account_folder(backend, name, typed_dir)
        .ok_or_else(|| "no home folder found; type the account folder".to_string())?;
    let updated = set_account_toml(raw, backend, name, Some(&dir))?;
    ZealConfig::parse(Path::new("config.toml"), &updated).map_err(|err| err.to_string())?;
    Ok(updated)
}

/// Adds, updates, or removes one named account under `[accounts.claude]` or `[accounts.codex]`,
/// preserving comments, line endings, and unrelated settings.
///
/// Pass `dir: Some(path)` to set `name = '<path>'`, or `dir: None` to remove `name`.
pub fn set_account_toml(
    raw: &str,
    backend: BackendKind,
    name: &str,
    dir: Option<&Path>,
) -> Result<String, String> {
    let subtable = match backend {
        BackendKind::Claude => "claude",
        BackendKind::Codex => "codex",
        _ => return Err("accounts are only supported for Claude Code and Codex".to_string()),
    };
    if name.is_empty() {
        return Err("account name must not be empty".to_string());
    }
    let dir_str = match dir {
        Some(path) => {
            validate_account_name(name)?;
            check_root_form(path)?;
            let s = path
                .to_str()
                .ok_or_else(|| "account folder must be valid UTF-8".to_string())?;
            Some(s)
        }
        None => None,
    };

    let before: toml::Table = toml::from_str(raw)
        .map_err(|_| "config.toml has syntax errors; edit it in Settings -> Config".to_string())?;
    if let Some(accounts_val) = before.get("accounts") {
        let Some(accounts_tbl) = accounts_val.as_table() else {
            return Err("[accounts] is not a table; edit config.toml directly".to_string());
        };
        if let Some(sub_val) = accounts_tbl.get(subtable)
            && !sub_val.is_table()
        {
            return Err(format!(
                "[accounts.{subtable}] is not a table; edit config.toml directly"
            ));
        }
    }

    let formatted_key = format_toml_key(name);
    let value_literal = dir_str.map(|s| {
        if !s.contains('\'') && !s.chars().any(char::is_control) {
            format!("'{s}'")
        } else {
            toml::Value::String(s.to_string()).to_string()
        }
    });
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };

    let mut lines = split_toml_lines(raw);
    let mut current_table: Vec<String> = Vec::new();
    let mut table_header_count = 0usize;
    let mut in_target_table = false;
    let mut table_insert_idx: Option<usize> = None;
    let mut key_line_idx: Option<usize> = None;
    let mut multiline_delim: Option<&'static str> = None;
    let mut bracket_depth: i32 = 0;
    let mut brace_depth: i32 = 0;
    let target_table = ["accounts".to_string(), subtable.to_string()];

    for (idx, (line, _)) in lines.iter().enumerate() {
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            if in_target_table
                && multiline_delim.is_none()
                && bracket_depth == 0
                && brace_depth == 0
            {
                table_insert_idx = Some(idx + 1);
            }
            continue;
        }
        if bracket_depth > 0 || brace_depth > 0 {
            let (bd, cd, md) = scan_toml_nesting(line, bracket_depth, brace_depth);
            bracket_depth = bd;
            brace_depth = cd;
            multiline_delim = md;
            if in_target_table
                && multiline_delim.is_none()
                && bracket_depth == 0
                && brace_depth == 0
            {
                table_insert_idx = Some(idx + 1);
            }
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            let header = strip_toml_comment(trimmed);
            let is_array = header.starts_with("[[");
            let inner = if is_array {
                header.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"))
            } else {
                header.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            }
            .ok_or_else(|| {
                format!("complex TOML header near [accounts.{subtable}]; edit config.toml directly")
            })?;
            let path = parse_toml_key_path(inner).ok_or_else(|| {
                format!("complex TOML header near [accounts.{subtable}]; edit config.toml directly")
            })?;
            if is_array && (path.as_slice() == ["accounts"] || path == target_table) {
                return Err(format!(
                    "[accounts.{subtable}] is an array of tables; edit config.toml directly"
                ));
            }
            current_table = path;
            if current_table == target_table {
                table_header_count += 1;
                if table_header_count > 1 {
                    return Err(format!(
                        "duplicate [accounts.{subtable}] header; edit config.toml directly"
                    ));
                }
                in_target_table = true;
                table_insert_idx = Some(idx + 1);
            } else {
                in_target_table = false;
            }
            continue;
        }

        let Some((lhs, rhs)) = line.split_once('=') else {
            return Err("unrecognized line in config.toml; edit it directly".to_string());
        };
        let lhs_path = parse_toml_key_path(lhs)
            .ok_or_else(|| "unrecognized key in config.toml; edit it directly".to_string())?;
        let mut full_path = current_table.clone();
        full_path.extend(lhs_path.iter().cloned());

        if full_path.as_slice() == ["accounts"] || full_path == target_table {
            return Err(format!(
                "[accounts.{subtable}] uses inline or dotted keys; edit config.toml directly"
            ));
        }

        let (bd, cd, md) = scan_toml_nesting(rhs, 0, 0);
        if full_path.len() == 3
            && full_path[0] == "accounts"
            && full_path[1] == subtable
            && full_path[2] == name
        {
            if !in_target_table || lhs_path.as_slice() != [name] {
                return Err(format!(
                    "[accounts.{subtable}].{formatted_key} uses dotted keys; edit config.toml directly"
                ));
            }
            if bd > 0 || cd > 0 || md.is_some() {
                return Err(format!(
                    "'{name}' spans multiple lines; edit config.toml directly"
                ));
            }
            if key_line_idx.is_some() {
                return Err(format!("duplicate key '{name}'; edit config.toml directly"));
            }
            key_line_idx = Some(idx);
        }

        if in_target_table && bd == 0 && cd == 0 && md.is_none() {
            table_insert_idx = Some(idx + 1);
        }
        bracket_depth = bd;
        brace_depth = cd;
        multiline_delim = md;
    }

    match value_literal {
        Some(val_lit) => {
            if let Some(idx) = key_line_idx {
                let (content, ending) = &lines[idx];
                let (lhs, rhs) = content.split_once('=').ok_or_else(|| {
                    format!("could not update '{name}'; edit config.toml directly")
                })?;
                let comment = trailing_toml_comment(rhs)?;
                let eq_space = if lhs.ends_with(' ') || lhs.ends_with('\t') {
                    ""
                } else {
                    " "
                };
                let ending_owned = ending.clone();
                lines[idx] = (format!("{lhs}{eq_space}= {val_lit}{comment}"), ending_owned);
            } else if let Some(insert_idx) = table_insert_idx {
                if insert_idx > 0 && lines[insert_idx - 1].1.is_empty() {
                    lines[insert_idx - 1].1 = nl.to_string();
                }
                lines.insert(
                    insert_idx,
                    (format!("{formatted_key} = {val_lit}"), nl.to_string()),
                );
            } else {
                if !lines.is_empty() {
                    if let Some(last) = lines.last_mut()
                        && last.1.is_empty()
                    {
                        last.1 = nl.to_string();
                    }
                    if lines.last().is_some_and(|(txt, _)| !txt.trim().is_empty()) {
                        lines.push((String::new(), nl.to_string()));
                    }
                }
                lines.push((format!("[accounts.{subtable}]"), nl.to_string()));
                lines.push((format!("{formatted_key} = {val_lit}"), nl.to_string()));
            }
        }
        None => {
            if let Some(idx) = key_line_idx {
                lines.remove(idx);
            } else {
                let existed = before
                    .get("accounts")
                    .and_then(toml::Value::as_table)
                    .and_then(|a| a.get(subtable))
                    .and_then(toml::Value::as_table)
                    .is_some_and(|s| s.contains_key(name));
                if !existed {
                    return Ok(raw.to_string());
                }
                return Err(format!(
                    "[accounts.{subtable}].{formatted_key} uses inline or dotted keys; edit config.toml directly"
                ));
            }
        }
    }

    let mut output = String::new();
    for (content, ending) in lines {
        output.push_str(&content);
        output.push_str(&ending);
    }

    let after: toml::Table = toml::from_str(&output)
        .map_err(|_| "generated config.toml failed validation; edit it directly".to_string())?;
    let mut expected = before;
    match dir_str {
        Some(s) => {
            let accounts_val = expected
                .entry("accounts".to_string())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            let toml::Value::Table(accounts_tbl) = accounts_val else {
                return Err("[accounts] is not a table; edit config.toml directly".to_string());
            };
            let sub_val = accounts_tbl
                .entry(subtable.to_string())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            let toml::Value::Table(sub_tbl) = sub_val else {
                return Err(format!(
                    "[accounts.{subtable}] is not a table; edit config.toml directly"
                ));
            };
            sub_tbl.insert(name.to_string(), toml::Value::String(s.to_string()));
        }
        None => {
            if let Some(toml::Value::Table(accounts_tbl)) = expected.get_mut("accounts")
                && let Some(toml::Value::Table(sub_tbl)) = accounts_tbl.get_mut(subtable)
            {
                sub_tbl.remove(name);
            }
        }
    }
    if after != expected {
        return Err(format!(
            "refused to apply ambiguous edit to [accounts.{subtable}].{formatted_key}"
        ));
    }
    ZealConfig::parse(Path::new("config.toml"), &output).map_err(|err| err.to_string())?;
    Ok(output)
}

fn format_toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_string()
    } else {
        toml::Value::String(key.to_string()).to_string()
    }
}

fn parse_toml_key_path(key: &str) -> Option<Vec<String>> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let wrapped = format!("[{key}]\n");
    let mut table: toml::Table = toml::from_str(&wrapped).ok()?;
    let mut path = Vec::new();
    loop {
        if table.len() != 1 {
            return None;
        }
        let (k, v) = table.into_iter().next()?;
        path.push(k);
        match v {
            toml::Value::Table(next) if !next.is_empty() => table = next,
            toml::Value::Table(_) => return Some(path),
            _ => return None,
        }
    }
}

fn upsert_toml_string_key(
    raw: &str,
    target_table: &str,
    target_key: &str,
    value: &str,
) -> Result<String, String> {
    let value = toml::Value::String(value.to_string());
    upsert_toml_key(raw, target_table, target_key, value)
}

fn upsert_toml_key(
    raw: &str,
    target_table: &str,
    target_key: &str,
    value: toml::Value,
) -> Result<String, String> {
    let before: toml::Table = toml::from_str(raw)
        .map_err(|_| "config.toml has syntax errors; edit it in Settings -> Config".to_string())?;
    let value_literal = value.to_string();
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };

    let mut lines = split_toml_lines(raw);
    let mut current_table = String::new();
    let mut table_header_count = 0usize;
    let mut in_target_table = false;
    let mut table_insert_idx: Option<usize> = None;
    let mut key_line_idx: Option<usize> = None;
    let mut multiline_delim: Option<&'static str> = None;
    let mut bracket_depth: i32 = 0;
    let mut brace_depth: i32 = 0;

    for (idx, (line, _)) in lines.iter().enumerate() {
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            continue;
        }
        if bracket_depth > 0 || brace_depth > 0 {
            let (bd, cd, md) = scan_toml_nesting(line, bracket_depth, brace_depth);
            bracket_depth = bd;
            brace_depth = cd;
            multiline_delim = md;
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            let header = strip_toml_comment(trimmed);
            let is_array = header.starts_with("[[");
            let name = if is_array {
                header.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"))
            } else {
                header.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            }
            .ok_or_else(|| format!("complex TOML header near [{target_table}]"))?;
            let normalized = name.split('.').map(str::trim).collect::<Vec<_>>().join(".");
            if is_array && normalized == target_table {
                return Err(format!(
                    "[{target_table}] is an array of tables; edit config.toml directly"
                ));
            }
            current_table = normalized;
            if current_table == target_table {
                table_header_count += 1;
                if table_header_count > 1 {
                    return Err(format!(
                        "duplicate [{target_table}] header; edit config.toml directly"
                    ));
                }
                in_target_table = true;
                table_insert_idx = Some(idx + 1);
            } else {
                in_target_table = false;
            }
            continue;
        }

        let Some((lhs, rhs)) = line.split_once('=') else {
            return Err("unrecognized line in config.toml; edit it directly".to_string());
        };
        let lhs_trimmed = lhs.trim();
        if current_table.is_empty()
            && (lhs_trimmed == target_table || lhs_trimmed.starts_with(&format!("{target_table}.")))
        {
            return Err(format!(
                "[{target_table}] uses inline or dotted keys; edit config.toml directly"
            ));
        }

        let (bd, cd, md) = scan_toml_nesting(rhs, 0, 0);
        if in_target_table {
            table_insert_idx = Some(idx + 1);
            if lhs_trimmed == target_key {
                if bd > 0 || cd > 0 || md.is_some() {
                    return Err(format!(
                        "'{target_key}' spans multiple lines; edit config.toml directly"
                    ));
                }
                if key_line_idx.is_some() {
                    return Err(format!(
                        "duplicate key '{target_key}'; edit config.toml directly"
                    ));
                }
                key_line_idx = Some(idx);
            }
        }
        bracket_depth = bd;
        brace_depth = cd;
        multiline_delim = md;
    }

    if let Some(idx) = key_line_idx {
        let (content, ending) = &lines[idx];
        let (lhs, rhs) = content
            .split_once('=')
            .ok_or_else(|| format!("could not update '{target_key}'; edit config.toml directly"))?;
        let comment = trailing_toml_comment(rhs)?;
        let eq_space = if lhs.ends_with(' ') || lhs.ends_with('\t') {
            ""
        } else {
            " "
        };
        let ending_owned = ending.clone();
        lines[idx] = (
            format!("{lhs}{eq_space}= {value_literal}{comment}"),
            ending_owned,
        );
    } else if let Some(insert_idx) = table_insert_idx {
        if insert_idx > 0 && lines[insert_idx - 1].1.is_empty() {
            lines[insert_idx - 1].1 = nl.to_string();
        }
        lines.insert(
            insert_idx,
            (format!("{target_key} = {value_literal}"), nl.to_string()),
        );
    } else {
        if !lines.is_empty() {
            if let Some(last) = lines.last_mut()
                && last.1.is_empty()
            {
                last.1 = nl.to_string();
            }
            if lines.last().is_some_and(|(txt, _)| !txt.trim().is_empty()) {
                lines.push((String::new(), nl.to_string()));
            }
        }
        lines.push((format!("[{target_table}]"), nl.to_string()));
        lines.push((format!("{target_key} = {value_literal}"), nl.to_string()));
    }

    let mut output = String::new();
    for (content, ending) in lines {
        output.push_str(&content);
        output.push_str(&ending);
    }

    let after: toml::Table = toml::from_str(&output)
        .map_err(|_| "generated config.toml failed validation; edit it directly".to_string())?;
    let mut expected = before;
    let table_val = expected
        .entry(target_table.to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let toml::Value::Table(tbl) = table_val else {
        return Err(format!(
            "[{target_table}] is not a table; edit config.toml directly"
        ));
    };
    tbl.insert(target_key.to_string(), value);
    if after != expected {
        return Err(format!(
            "refused to apply ambiguous edit to [{target_table}].{target_key}"
        ));
    }
    Ok(output)
}

fn split_toml_lines(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > start && bytes[i - 1] == b'\r' {
                out.push((raw[start..i - 1].to_string(), "\r\n".to_string()));
            } else {
                out.push((raw[start..i].to_string(), "\n".to_string()));
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < raw.len() {
        out.push((raw[start..].to_string(), String::new()));
    }
    out
}

fn strip_toml_comment(trimmed: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return trimmed[..idx].trim_end(),
            _ => {}
        }
    }
    trimmed
}

fn trailing_toml_comment(rhs: &str) -> Result<&str, String> {
    let trimmed = rhs.trim_start();
    if trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
        return Err("multi-line string value; edit config.toml directly".to_string());
    }
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut brackets = 0i32;
    let mut braces = 0i32;
    for (idx, ch) in rhs.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '[' if !in_double && !in_single => brackets += 1,
            ']' if !in_double && !in_single => brackets -= 1,
            '{' if !in_double && !in_single => braces += 1,
            '}' if !in_double && !in_single => braces -= 1,
            '#' if !in_double && !in_single => {
                let ws_start = rhs[..idx].trim_end_matches([' ', '\t']).len();
                return Ok(&rhs[ws_start..]);
            }
            _ => {}
        }
    }
    if brackets != 0 || braces != 0 {
        return Err("unclosed bracket or brace; edit config.toml directly".to_string());
    }
    Ok("")
}

fn scan_toml_nesting(
    line: &str,
    mut brackets: i32,
    mut braces: i32,
) -> (i32, i32, Option<&'static str>) {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_double && !in_single {
            if b == b'#' {
                break;
            }
            if bytes[i..].starts_with(b"\"\"\"") {
                if let Some(end) = bytes[i + 3..].windows(3).position(|w| w == b"\"\"\"") {
                    i += 6 + end;
                    continue;
                }
                return (brackets, braces, Some("\"\"\""));
            }
            if bytes[i..].starts_with(b"'''") {
                if let Some(end) = bytes[i + 3..].windows(3).position(|w| w == b"'''") {
                    i += 6 + end;
                    continue;
                }
                return (brackets, braces, Some("'''"));
            }
        }
        match b {
            b'\\' if in_double => escaped = true,
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b'[' if !in_double && !in_single => brackets += 1,
            b']' if !in_double && !in_single => brackets -= 1,
            b'{' if !in_double && !in_single => braces += 1,
            b'}' if !in_double && !in_single => braces -= 1,
            _ => {}
        }
        i += 1;
    }
    (brackets, braces, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_default_backend_defaults_to_none_and_parses() {
        assert_eq!(RoutingConfig::default().default_backend, None);
        let parsed = ZealConfig::parse(
            Path::new("config.toml"),
            "[routing]\ndefault_backend = \"codex\"\n",
        )
        .expect("parse routing.default_backend");
        assert_eq!(parsed.routing.default_backend, Some(BackendKind::Codex));
    }

    #[test]
    fn set_default_backend_toml_preserves_comments_and_updates_keys() {
        let initial = "# user comment\n[logging]\nlevel = \"debug\"\n\n[routing]\ndefault_backend = \"claude\" # keep\n";
        let updated =
            set_default_backend_toml(initial, BackendKind::Native, Some("openai/gpt-5.4"), None)
                .expect("update toml");
        assert!(updated.contains("# user comment"));
        assert!(updated.contains("level = \"debug\""));
        assert!(updated.contains("default_backend = \"native\" # keep"));
        assert!(updated.contains("[llm]\ndefault_model = \"openai/gpt-5.4\""));
        let parsed = ZealConfig::parse(Path::new("config.toml"), &updated).expect("reparse");
        assert_eq!(parsed.routing.default_backend, Some(BackendKind::Native));
        assert_eq!(parsed.llm.default_model, "openai/gpt-5.4");

        // Switching to a CLI backend with a model must leave [llm] default_model untouched.
        let claude_updated =
            set_default_backend_toml(&updated, BackendKind::Claude, Some("claude-opus-4-6"), None)
                .expect("update claude");
        let claude_parsed =
            ZealConfig::parse(Path::new("config.toml"), &claude_updated).expect("reparse claude");
        assert_eq!(
            claude_parsed.routing.default_backend,
            Some(BackendKind::Claude)
        );
        assert_eq!(claude_parsed.llm.default_model, "openai/gpt-5.4");
    }

    #[test]
    fn set_default_backend_toml_handles_empty_and_refuses_inline_table() {
        let updated = set_default_backend_toml("", BackendKind::Codex, None, None).expect("empty");
        assert_eq!(updated, "[routing]\ndefault_backend = \"codex\"\n");
        let err = set_default_backend_toml(
            "routing = { default_backend = \"claude\" }\n",
            BackendKind::Codex,
            None,
            None,
        )
        .expect_err("inline table must be refused");
        assert!(err.contains("routing"), "{err}");
    }

    #[test]
    fn tui_config_defaults_parses_and_validates() {
        let defaults = ZealConfig::default();
        assert_eq!(defaults.tui.theme, "default");
        assert!(defaults.tui.shortcuts.is_empty());

        let parsed = ZealConfig::parse(
            Path::new("config.toml"),
            "[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\nsessions = \"ctrl+k\"\n",
        )
        .expect("parse valid [tui]");
        assert_eq!(parsed.tui.theme, "ocean");
        assert_eq!(
            parsed.tui.shortcuts.get("help").map(String::as_str),
            Some("f2")
        );
        assert_eq!(
            parsed.tui.shortcuts.get("sessions").map(String::as_str),
            Some("ctrl+k")
        );

        let bad_theme = ZealConfig::parse(Path::new("config.toml"), "[tui]\ntheme = \"neon\"\n")
            .expect_err("invalid theme must fail");
        assert!(bad_theme.to_string().contains("[tui]"), "{bad_theme}");

        let empty_shortcut = ZealConfig::parse(
            Path::new("config.toml"),
            "[tui.shortcuts]\nhelp = \"   \"\n",
        )
        .expect_err("empty shortcut must fail");
        assert!(
            empty_shortcut.to_string().contains("[tui]"),
            "{empty_shortcut}"
        );
    }

    #[test]
    fn tui_toml_helpers_preserve_comments_crlf_and_desktop_bindings() {
        let initial = "# header\r\n[keybindings]\r\npreset = \"vim\"\r\n\r\n[keybindings.bindings]\r\npalette = \"ctrl+shift+p\"\r\n\r\n[tui]\r\ntheme = \"amber\" # warm\r\n\r\n[tui.shortcuts]\r\nhelp = \"f2\"\r\nsessions = \"ctrl+k\"\r\n\r\n[logging]\r\nlevel = \"debug\"\r\n";

        let themed = set_tui_theme_toml(initial, "forest").expect("set theme");
        assert!(themed.contains("\r\n"), "must preserve CRLF:\n{themed:?}");
        assert!(themed.contains("# header"));
        assert!(themed.contains("theme = \"forest\" # warm"));
        assert!(themed.contains("palette = \"ctrl+shift+p\""));
        assert!(themed.contains("help = \"f2\""));

        assert!(set_tui_theme_toml(initial, "invalid").is_err());

        let cleared = reset_tui_shortcuts_toml(&themed).expect("reset shortcuts");
        assert!(cleared.contains("\r\n"), "must preserve CRLF:\n{cleared:?}");
        assert!(cleared.contains("theme = \"forest\" # warm"));
        assert!(cleared.contains("palette = \"ctrl+shift+p\""));
        assert!(cleared.contains("[logging]\r\nlevel = \"debug\""));
        assert!(!cleared.contains("[tui.shortcuts]"));
        assert!(!cleared.contains("help = \"f2\""));
        let parsed =
            ZealConfig::parse(Path::new("config.toml"), &cleared).expect("reparse cleared");
        assert_eq!(parsed.tui.theme, "forest");
        assert!(parsed.tui.shortcuts.is_empty());
        assert_eq!(
            parsed
                .keybindings
                .bindings
                .get("palette")
                .map(String::as_str),
            Some("ctrl+shift+p")
        );

        let reset = reset_tui_defaults_toml(&themed).expect("reset defaults");
        assert!(reset.contains("\r\n"), "must preserve CRLF:\n{reset:?}");
        assert!(reset.contains("theme = \"default\" # warm"));
        assert!(reset.contains("palette = \"ctrl+shift+p\""));
        assert!(!reset.contains("[tui.shortcuts]"));
        let parsed = ZealConfig::parse(Path::new("config.toml"), &reset).expect("reparse reset");
        assert_eq!(parsed.tui.theme, "default");
        assert!(parsed.tui.shortcuts.is_empty());
        assert_eq!(parsed.keybindings.preset, "vim");
        assert_eq!(
            parsed
                .keybindings
                .bindings
                .get("palette")
                .map(String::as_str),
            Some("ctrl+shift+p")
        );

        // Trailing [tui.shortcuts] block without subsequent section.
        let trailing = "[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\n";
        let trailing_cleared = reset_tui_shortcuts_toml(trailing).expect("trailing reset");
        assert_eq!(trailing_cleared, "[tui]\ntheme = \"ocean\"\n");

        // Inline and dotted forms are refused cleanly.
        assert!(
            reset_tui_shortcuts_toml(
                "tui = { theme = \"ocean\", shortcuts = { help = \"f2\" } }\n"
            )
            .is_err()
        );
        assert!(reset_tui_shortcuts_toml("[tui]\nshortcuts = { help = \"f2\" }\n").is_err());
        assert!(reset_tui_shortcuts_toml("tui.shortcuts.help = \"f2\"\n").is_err());
    }

    #[test]
    fn files_preferences_have_defaults_and_bounds() {
        let parse = |raw: &str| ZealConfig::parse(Path::new("config.toml"), raw);
        let defaults = parse("").expect("empty").files;
        assert!(defaults.line_numbers && !defaults.word_wrap && !defaults.expand_diffs);
        assert_eq!(defaults.tab_width, 4);
        assert!(parse("[files]\ntab_width = 2\n").is_ok());
        assert!(parse("[files]\ntab_width = 0\n").is_err());
        assert!(parse("[files]\ntab_width = 17\n").is_err());
    }
}
