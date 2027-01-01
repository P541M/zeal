//! Pure state reducer and ratatui renderer for the Zeal TUI.

use crate::approval_view;
use crate::composer;
use crate::diff_view::DiffReviewState;
use crate::keys::{Movement, Preset, TuiShortcutAction, TuiShortcuts, movement_for};
use crate::login_view::ProviderLoginModalState;
use crate::markdown::render_markdown_lines_with_theme;
use crate::queue_view::QueueDrawerState;
use crate::settings_view::{SettingsContext, SettingsModalState, SettingsTab};
use crate::side_view::SideChatView;
use crate::slash::AccountCommand;
use crate::slash::ExtensionSection;
use crate::theme::{Theme, ThemePreset};
use crate::trust_view::{TrustReview, escape_untrusted};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use std::cell::Cell;
use std::path::Path;
use zeal_core::ProviderId;
use zeal_core::config::{
    TUI_THEMES, ZealConfig, reset_tui_shortcuts_toml, set_default_backend_toml, set_tui_theme_toml,
};
use zeal_core::parse_provider_and_model;
use zeal_core::{account_folder, add_account_toml, set_account_toml};
use zeal_protocol::recovery::{QueuedMessages, continue_prompt, reset_text};
use zeal_protocol::{
    AdvertisedModel, ApiKeySource, AttachedItem, AutonomyMode, BackendAvailability, BackendKind,
    CheckpointKind, CheckpointSummary, CliSignIn, ClientCommand, EventEnvelope, ExtensionScope,
    LlmProviderKind, McpServerInfo, McpServerState, MemoryChange, MemoryEntry, MemoryProvenance,
    MemoryScope, ModelCatalog, PermissionRequestDetails, PinSource, PinnedItem, PluginInfo,
    ProviderHealthEntry, ProviderHealthStatus, ProviderKeyStatus, ProviderModels, SecretText,
    ServerEvent, SessionSummary, SkillInfo, SkillState, TurnFailureKind, UsageRow, WorkspaceRef,
    WorkspaceTrustState,
};

/// Minimum supported terminal width (columns) for the full TUI layout.
pub const MIN_TERMINAL_WIDTH: u16 = 40;

/// Minimum supported terminal height (rows) for the full TUI layout.
pub const MIN_TERMINAL_HEIGHT: u16 = 10;

/// Transport mode displayed in the TUI status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionMode {
    Daemon,
    InProcess,
}

impl ConnectionMode {
    /// Returns the human-readable status bar label for this connection mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::InProcess => "in-process",
        }
    }
}

/// Active overlay modal shown on top of the Option A single-column workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveModal {
    #[default]
    None,
    Sessions {
        selected: usize,
    },
    ModelMode {
        selected: usize,
    },
    Trust {
        scroll: usize,
    },
    /// Full-screen scrollable permission request review (`Ctrl+E`).
    PermissionReview {
        scroll: usize,
    },
    Rewind {
        selected: usize,
        /// The user chose a checkpoint and must confirm it.
        confirm: bool,
    },
    DiffReview,
    Handoff {
        selected: usize,
    },
    Queue,
    /// Retrying the last turn can repeat what its tools did.
    ConfirmRetry,
    /// Profile, skills, configuration, and storage.
    Settings,
    /// Keyboard shortcuts and slash-command reference.
    Help {
        scroll: usize,
    },
    /// Individual tool call inspector with scrollable output and paging.
    ToolInspector {
        selected: usize,
        detail_scroll: usize,
    },
    /// Guided provider CLI sign-in / sign-out modal.
    ProviderLogin,
}

/// Target option shown in the `Ctrl+H` backend handoff modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffOption {
    pub label: &'static str,
    pub backend: BackendKind,
    pub acp_agent: Option<&'static str>,
}

/// Ordered items displayed inside the `Ctrl+H` handoff modal.
pub const HANDOFF_OPTIONS: &[HandoffOption] = &[
    HandoffOption {
        label: "Handoff to Claude Code",
        backend: BackendKind::Claude,
        acp_agent: None,
    },
    HandoffOption {
        label: "Handoff to Codex CLI",
        backend: BackendKind::Codex,
        acp_agent: None,
    },
    HandoffOption {
        label: "Handoff to Native Rust Agent",
        backend: BackendKind::Native,
        acp_agent: None,
    },
    HandoffOption {
        label: "Handoff to ACP: agy",
        backend: BackendKind::Acp,
        acp_agent: Some("agy"),
    },
    HandoffOption {
        label: "Handoff to ACP: gemini",
        backend: BackendKind::Acp,
        acp_agent: Some("gemini"),
    },
    HandoffOption {
        label: "Handoff to ACP: opencode",
        backend: BackendKind::Acp,
        acp_agent: Some("opencode"),
    },
    HandoffOption {
        label: "Handoff to Echo",
        backend: BackendKind::Echo,
        acp_agent: None,
    },
];

/// Option shown in the `Ctrl+P` Mode / Backend picker modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelModeOption {
    SetAutonomy(AutonomyMode),
    SetBackend(BackendKind),
    SetAcpAgent(&'static str),
}

impl ModelModeOption {
    /// Returns the display label for this modal item.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::SetAutonomy(AutonomyMode::Plan) => "Mode: Plan (read-only)",
            Self::SetAutonomy(AutonomyMode::Supervised) => "Mode: Supervised (ask on edits/shell)",
            Self::SetAutonomy(AutonomyMode::AutoWorkspace) => {
                "Mode: Auto-Workspace (auto edits + safe shell)"
            }
            Self::SetAutonomy(AutonomyMode::Yolo) => "Mode: Yolo (auto-approve non-protected)",
            Self::SetBackend(BackendKind::Native) => "Backend: Native Rust Agent",
            Self::SetBackend(BackendKind::Claude) => "Backend: Claude Code",
            Self::SetBackend(BackendKind::Codex) => "Backend: Codex CLI",
            Self::SetBackend(BackendKind::Acp) => "Backend: ACP",
            Self::SetBackend(BackendKind::Echo) => "Backend: Echo",
            Self::SetAcpAgent("agy") => "ACP: agy",
            Self::SetAcpAgent("gemini") => "ACP: gemini",
            Self::SetAcpAgent("opencode") => "ACP: opencode",
            Self::SetAcpAgent(_) => "ACP: custom",
        }
    }
}

/// Ordered items displayed inside the `Ctrl+P` modal.
pub const MODEL_MODE_OPTIONS: &[ModelModeOption] = &[
    ModelModeOption::SetAutonomy(AutonomyMode::Plan),
    ModelModeOption::SetAutonomy(AutonomyMode::Supervised),
    ModelModeOption::SetAutonomy(AutonomyMode::AutoWorkspace),
    ModelModeOption::SetBackend(BackendKind::Claude),
    ModelModeOption::SetBackend(BackendKind::Codex),
    ModelModeOption::SetBackend(BackendKind::Native),
    ModelModeOption::SetAcpAgent("agy"),
    ModelModeOption::SetAcpAgent("gemini"),
    ModelModeOption::SetAcpAgent("opencode"),
    ModelModeOption::SetBackend(BackendKind::Echo),
];

/// Resolved entry displayed in the `Ctrl+P` Mode / Backend selector modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelModeChoice {
    pub option: ModelModeOption,
    pub label: String,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub available: Option<bool>,
    pub is_active: bool,
    /// The user turned this provider off for new chats.
    pub off: bool,
}

/// Canonical model identifier used when selecting a specific native LLM provider.
fn canonical_native_model(provider: LlmProviderKind) -> &'static str {
    match provider {
        LlmProviderKind::Anthropic => "anthropic/claude-sonnet-4-6",
        LlmProviderKind::OpenAi => "openai/gpt-5.4",
        LlmProviderKind::Gemini => "gemini/gemini-2.5-pro",
    }
}

fn provider_display_name(provider: LlmProviderKind) -> &'static str {
    match provider {
        LlmProviderKind::Anthropic => "Anthropic",
        LlmProviderKind::OpenAi => "OpenAI",
        LlmProviderKind::Gemini => "Gemini",
    }
}

/// Inline permission prompt currently awaiting user action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub request_id: String,
    pub tool_name: String,
    pub summary: String,
    pub detail: String,
    pub details: Option<PermissionRequestDetails>,
}

impl PendingApproval {
    /// Returns `true` when this approval is for saving a memory entry.
    #[must_use]
    pub fn is_memory_save(&self) -> bool {
        self.tool_name == "save_memory"
    }

    /// Returns `true` when session-wide approval (`PermissionScope::Session`) is allowed.
    #[must_use]
    pub fn allows_session(&self) -> bool {
        zeal_protocol::permission::allows_session_approval(&self.tool_name, self.details.as_ref())
    }

    /// Returns `(server_name, is_project_server)` when this approval is for an MCP tool.
    #[must_use]
    pub fn mcp_server(&self) -> Option<(&str, bool)> {
        zeal_protocol::permission::mcp_server_info(&self.tool_name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TuiToolKind {
    Read,
    Search,
    Edit,
    Run,
    Plugin,
    Subagent,
    Other,
}

impl TuiToolKind {
    fn from_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        let has_word = |needle: &str| {
            lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| w == needle)
        };
        if lower.starts_with("mcp__") || has_word("plugin") {
            Self::Plugin
        } else if has_word("subagent") || has_word("agent") || has_word("spawn") || has_word("task")
        {
            Self::Subagent
        } else if has_word("edit")
            || has_word("write")
            || has_word("patch")
            || lower == "apply_patch"
            || lower == "filechange"
            || lower == "create_file"
            || lower == "delete_file"
        {
            Self::Edit
        } else if has_word("read") || has_word("view") || has_word("outline") || has_word("cat") {
            Self::Read
        } else if has_word("search")
            || has_word("grep")
            || has_word("glob")
            || lower == "list_files"
            || has_word("find")
            || has_word("symbol")
        {
            Self::Search
        } else if has_word("bash")
            || has_word("shell")
            || has_word("exec")
            || has_word("command")
            || has_word("run")
            || has_word("terminal")
        {
            Self::Run
        } else {
            Self::Other
        }
    }

    const fn is_exploration(self) -> bool {
        matches!(self, Self::Read | Self::Search)
    }

    const fn running_verb(self) -> &'static str {
        match self {
            Self::Read => "Reading",
            Self::Search => "Searching",
            Self::Edit => "Editing",
            Self::Run => "Running",
            Self::Plugin => "Calling",
            Self::Subagent | Self::Other => "Running",
        }
    }
}

fn format_tui_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", (ms as f64) / 1000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn format_tui_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", (bytes as f64) / 1024.0)
    } else {
        format!("{:.1} MiB", (bytes as f64) / (1024.0 * 1024.0))
    }
}

const MAX_TUI_TOOL_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolActivity {
    call_id: String,
    kind: TuiToolKind,
    tool_name: String,
    target: String,
    detail: Option<String>,
    result_summary: Option<String>,
    status: zeal_protocol::ToolCallStatus,
    duration_ms: Option<u64>,
    output: String,
    total_output_bytes: u64,
    truncated_at_capture: bool,
    has_more_output: bool,
    loading_more: bool,
}

impl ToolActivity {
    const fn is_error(&self) -> bool {
        matches!(
            self.status,
            zeal_protocol::ToolCallStatus::Failed | zeal_protocol::ToolCallStatus::Denied
        )
    }

    const fn status_token(&self) -> &'static str {
        match self.status {
            zeal_protocol::ToolCallStatus::Running => "… [RUN]",
            zeal_protocol::ToolCallStatus::Completed => "✓ [OK]",
            zeal_protocol::ToolCallStatus::Cancelled => "× [CANCELLED]",
            zeal_protocol::ToolCallStatus::Denied => "! [DENIED]",
            zeal_protocol::ToolCallStatus::Failed => "✗ [ERR]",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolGroupItem {
    items: Vec<ToolActivity>,
    expanded: bool,
    user_toggled: bool,
}

impl ToolGroupItem {
    fn summary_label(&self) -> String {
        let mut read = 0usize;
        let mut searched = 0usize;
        let mut edited = 0usize;
        let mut ran = 0usize;
        let mut other = 0usize;
        let mut failed = 0usize;
        let mut denied = 0usize;
        let mut cancelled = 0usize;
        let mut running: Option<&ToolActivity> = None;

        for t in &self.items {
            match t.status {
                zeal_protocol::ToolCallStatus::Running => running = Some(t),
                zeal_protocol::ToolCallStatus::Failed => failed += 1,
                zeal_protocol::ToolCallStatus::Denied => denied += 1,
                zeal_protocol::ToolCallStatus::Cancelled => cancelled += 1,
                zeal_protocol::ToolCallStatus::Completed => {}
            }
            if t.status != zeal_protocol::ToolCallStatus::Running {
                match t.kind {
                    TuiToolKind::Read => read += 1,
                    TuiToolKind::Search => searched += 1,
                    TuiToolKind::Edit => edited += 1,
                    TuiToolKind::Run => ran += 1,
                    TuiToolKind::Plugin | TuiToolKind::Subagent | TuiToolKind::Other => other += 1,
                }
            }
        }

        let mut parts = Vec::new();
        if let Some(active) = running {
            let target = if active.target.is_empty() {
                active.tool_name.as_str()
            } else {
                active.target.as_str()
            };
            let short = truncate_single_line(target, 40);
            parts.push(format!("{} {short}…", active.kind.running_verb()));
        }
        if read > 0 {
            parts.push(format!(
                "Read {read} {}",
                if read == 1 { "file" } else { "files" }
            ));
        }
        if searched > 0 {
            parts.push(format!(
                "{searched} {}",
                if searched == 1 { "search" } else { "searches" }
            ));
        }
        if edited > 0 {
            let prefix = if parts.is_empty() { "Edited" } else { "edited" };
            parts.push(format!(
                "{prefix} {edited} {}",
                if edited == 1 { "file" } else { "files" }
            ));
        }
        if ran > 0 {
            let prefix = if parts.is_empty() { "Ran" } else { "ran" };
            parts.push(format!(
                "{prefix} {ran} {}",
                if ran == 1 { "command" } else { "commands" }
            ));
        }
        if other > 0 {
            parts.push(format!(
                "{other} {}",
                if other == 1 { "tool" } else { "tools" }
            ));
        }
        if failed > 0 {
            parts.push(format!("[ERR] {failed} failed"));
        }
        if denied > 0 {
            parts.push(format!("[DENIED] {denied} denied"));
        }
        if cancelled > 0 {
            parts.push(format!("[CANCELLED] {cancelled} cancelled"));
        }
        if parts.is_empty() {
            "Tool activity".to_string()
        } else {
            parts.join(" · ")
        }
    }

    fn total_duration_ms(&self) -> Option<u64> {
        let mut any = false;
        let mut sum = 0u64;
        for t in &self.items {
            if let Some(ms) = t.duration_ms {
                any = true;
                sum = sum.saturating_add(ms);
            }
        }
        any.then_some(sum)
    }

    fn has_error(&self) -> bool {
        self.items.iter().any(ToolActivity::is_error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TranscriptItem {
    User { content: String, seq: u64 },
    Assistant(String),
    Thinking(String),
    System(String),
    ToolGroup(ToolGroupItem),
    TurnSummary(Box<zeal_protocol::TurnSummary>),
    Recovery(Box<FailedTurn>),
}

/// A turn that did not complete, with what the user can do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FailedTurn {
    turn_seq: u64,
    kind: TurnFailureKind,
    reason: String,
    hint: Option<String>,
    reset_at_unix: Option<i64>,
    has_partial_output: bool,
    had_side_effects: bool,
    ambiguous_tools: bool,
    affected_tools: Vec<String>,
}

impl FailedTurn {
    /// Whether the turn got far enough to go on from there.
    const fn can_continue(&self) -> bool {
        self.has_partial_output || self.had_side_effects
    }
}

/// A prompt that was sent, until the session shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingSubmission {
    session_id: String,
    content: String,
    /// Only a later message can be this one.
    baseline_seq: u64,
    /// The composer shows it again. It can still turn out that it arrived.
    restored: bool,
}

/// Pure UI state for the interactive Zeal terminal shell.
#[derive(Debug)]
pub struct TuiApp {
    mode: ConnectionMode,
    session_id: Option<String>,
    agent_state: String,
    autonomy_mode: AutonomyMode,
    active_backend: BackendKind,
    model: Option<String>,
    model_report: Option<zeal_protocol::ModelReport>,
    acp_agent: Option<String>,
    explicit_backend: bool,
    session_backend_known: bool,
    settings_raw_toml: Option<SecretText>,
    settings_sha256: Option<String>,
    provider_keys: Vec<ProviderKeyStatus>,
    available_backends: Vec<BackendAvailability>,
    settings_loaded: bool,
    startup_guidance_checked: bool,
    startup_guidance_notice: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    rate_limit_notice: Option<String>,
    provider_health: Vec<ProviderHealthEntry>,
    /// Models each CLI listed, from the last `ProviderModelsUpdated`.
    provider_models: Vec<ProviderModels>,
    /// CLI account folder of the session, or `None` for the default account.
    account: Option<String>,
    /// The chat's reasoning effort. Every backend switch has to send it again.
    reasoning_effort: Option<String>,
    items: Vec<TranscriptItem>,
    streaming_assistant: bool,
    streaming_thinking: bool,
    tool_tree_expanded: bool,
    pending_approvals: Vec<PendingApproval>,
    selected_approval: usize,
    sessions: Vec<SessionSummary>,
    /// Checkpoints of the session, newest first. `None` until the list has arrived.
    checkpoints: Option<Vec<CheckpointSummary>>,
    diff_review: DiffReviewState,
    queue_drawer: QueueDrawerState,
    plan_entries: Vec<zeal_protocol::PlanEntry>,
    preset: Preset,
    shortcuts: TuiShortcuts,
    settings: SettingsModalState,
    provider_login: ProviderLoginModalState,
    active_modal: ActiveModal,
    /// Why there is no connection to the daemon.
    disconnected: Option<String>,
    reconnecting: bool,
    /// Why the daemon said that it stops.
    daemon_stopping: Option<String>,
    queued_messages: QueuedMessages,
    pending_submission: Option<PendingSubmission>,
    /// A retry or continuation was sent and has not started yet.
    recovery_sent: bool,
    /// Lines about the error of the turn that is ending.
    turn_error_items: Vec<usize>,
    last_seq: u64,
    /// Commands that follow from received events, sent by the event loop.
    outbox: Vec<ClientCommand>,
    /// History is being replayed; only live events may trigger commands.
    replaying: bool,
    /// The version of the last update notice, which is not shown a second time.
    announced_update: Option<String>,
    /// An update notice that waits for the end of the replay.
    pending_update_line: Option<String>,
    trust: Option<TrustReview>,
    /// Review the user closed without trusting. It does not open by itself again.
    dismissed_trust: Option<TrustReview>,
    /// The user asked for the review, so it opens whatever the state is.
    trust_requested: bool,
    /// The last line of the review has been on screen. Set while rendering.
    trust_fully_shown: Cell<bool>,
    /// Largest useful scroll offset of the review. Set while rendering.
    trust_max_scroll: Cell<usize>,
    /// Largest useful scroll offset of the help overlay. Set while rendering.
    help_max_scroll: Cell<usize>,
    /// All text of the active permission request has been fully visible on screen. Set while rendering.
    approval_fully_shown: Cell<bool>,
    /// Largest useful scroll offset of the permission review modal. Set while rendering.
    approval_max_scroll: Cell<usize>,
    /// Last rendered terminal size, used to invalidate approval visibility on resize.
    approval_last_area: Cell<Option<(u16, u16)>>,
    side_chat: SideChatView,
    pending_extension_section: Option<ExtensionSection>,
    input: String,
    /// Byte offset of the active editing cursor inside `input`, always on a grapheme boundary.
    input_cursor: usize,
    /// First visible wrapped visual row of the composer. Stored in a [`Cell`] so
    /// `render(&self, frame)` keeps the cursor row inside the viewport.
    composer_scroll: Cell<usize>,
    /// Distance in wrapped display lines from the bottom of the transcript.
    /// Stored in a [`Cell`] so `render(&self, frame)` clamps it cleanly against
    /// the rendered wrapped line count.
    scroll_from_bottom: Cell<u16>,
    /// Whether the transcript follows new streaming output at the bottom.
    transcript_follow_bottom: Cell<bool>,
    /// Last rendered total wrapped transcript line count, used to anchor the
    /// viewport when the user is scrolled up while streaming.
    last_wrapped_total: Cell<u16>,
    /// Active terminal color palette (`NO_COLOR` / `TERM=dumb` aware).
    theme: Theme,
}

impl TuiApp {
    /// Creates a new [`TuiApp`] for the given connection mode and optional session ID,
    /// detecting color support from the process environment (`NO_COLOR`, `TERM`).
    #[must_use]
    pub fn new(mode: ConnectionMode, session_id: Option<String>) -> Self {
        Self::with_theme(mode, session_id, Theme::detect())
    }

    /// Creates a new [`TuiApp`] with an explicit [`Theme`].
    #[must_use]
    pub fn with_theme(mode: ConnectionMode, session_id: Option<String>, theme: Theme) -> Self {
        Self {
            mode,
            session_id,
            agent_state: "idle".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Claude,
            model: None,
            model_report: None,
            acp_agent: None,
            explicit_backend: false,
            session_backend_known: false,
            settings_raw_toml: None,
            settings_sha256: None,
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            settings_loaded: false,
            startup_guidance_checked: false,
            startup_guidance_notice: None,
            input_tokens: 0,
            output_tokens: 0,
            rate_limit_notice: None,
            provider_health: Vec::new(),
            provider_models: Vec::new(),
            account: None,
            reasoning_effort: None,
            items: Vec::new(),
            streaming_assistant: false,
            streaming_thinking: false,
            tool_tree_expanded: false,
            pending_approvals: Vec::new(),
            selected_approval: 0,
            sessions: Vec::new(),
            checkpoints: None,
            diff_review: DiffReviewState::default(),
            queue_drawer: QueueDrawerState::default(),
            plan_entries: Vec::new(),
            preset: Preset::default(),
            shortcuts: TuiShortcuts::default(),
            settings: SettingsModalState::default(),
            provider_login: ProviderLoginModalState::default(),
            active_modal: ActiveModal::None,
            disconnected: None,
            reconnecting: false,
            daemon_stopping: None,
            queued_messages: QueuedMessages::default(),
            pending_submission: None,
            recovery_sent: false,
            turn_error_items: Vec::new(),
            last_seq: 0,
            outbox: Vec::new(),
            replaying: true,
            announced_update: None,
            pending_update_line: None,
            trust: None,
            dismissed_trust: None,
            trust_requested: false,
            trust_fully_shown: Cell::new(false),
            trust_max_scroll: Cell::new(0),
            help_max_scroll: Cell::new(0),
            approval_fully_shown: Cell::new(false),
            approval_max_scroll: Cell::new(0),
            approval_last_area: Cell::new(None),
            side_chat: SideChatView::default(),
            pending_extension_section: None,
            input: String::new(),
            input_cursor: 0,
            composer_scroll: Cell::new(0),
            scroll_from_bottom: Cell::new(0),
            transcript_follow_bottom: Cell::new(true),
            last_wrapped_total: Cell::new(0),
            theme,
        }
    }

    /// Returns the active [`Theme`].
    #[must_use]
    pub const fn theme(&self) -> Theme {
        self.theme
    }

    /// Returns the active customizable TUI shortcut map.
    #[must_use]
    pub fn shortcuts(&self) -> &TuiShortcuts {
        &self.shortcuts
    }

    /// Returns the active movement preset name (`"standard"`, `"vim"`, or `"emacs"`).
    #[must_use]
    pub const fn preset_name(&self) -> &'static str {
        match self.preset {
            Preset::Standard => "standard",
            Preset::Vim => "vim",
            Preset::Emacs => "emacs",
        }
    }

    pub(crate) fn settings_takes_text(&self) -> bool {
        self.settings.takes_text()
    }

    /// Replaces the active [`Theme`].
    pub const fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Returns the currently active session ID, if known.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Returns the current agent state label (e.g. `"idle"`, `"streaming"`).
    #[must_use]
    pub fn agent_state(&self) -> &str {
        &self.agent_state
    }

    /// Returns the active backend of the current session.
    #[must_use]
    pub fn active_backend(&self) -> BackendKind {
        self.active_backend
    }

    /// Configures whether the launch backend was explicitly chosen (or attached to an
    /// existing session), suppressing first-launch default-backend guidance.
    pub fn set_explicit_backend(&mut self, explicit: bool) {
        self.explicit_backend = explicit;
    }

    /// Records the explicitly requested backend/model/agent for a newly created session.
    pub fn set_initial_session_backend(
        &mut self,
        backend: Option<BackendKind>,
        model: Option<String>,
        acp_agent: Option<String>,
    ) {
        if let Some(backend) = backend {
            self.active_backend = backend;
            self.session_backend_known = true;
        }
        if model.is_some() {
            self.model = model;
        }
        if acp_agent.is_some() {
            self.acp_agent = acp_agent;
        }
    }

    /// Returns the currently selected pending permission approval, if any.
    #[must_use]
    pub fn pending_approval(&self) -> Option<&PendingApproval> {
        self.pending_approvals.get(self.selected_approval)
    }

    /// Returns all pending permission approvals in arrival order.
    #[must_use]
    pub fn pending_approvals(&self) -> &[PendingApproval] {
        &self.pending_approvals
    }

    /// Returns the number of pending permission approvals.
    #[must_use]
    pub fn pending_approval_count(&self) -> usize {
        self.pending_approvals.len()
    }

    /// Returns the 0-based index of the currently selected pending approval, if any.
    #[must_use]
    pub fn selected_approval_index(&self) -> Option<usize> {
        (!self.pending_approvals.is_empty()).then_some(self.selected_approval)
    }

    /// Resets permission review visibility and scroll offset (fail-closed).
    fn reset_approval_review(&mut self) {
        self.approval_fully_shown.set(false);
        self.approval_max_scroll.set(0);
        if let ActiveModal::PermissionReview { scroll } = &mut self.active_modal {
            *scroll = 0;
        }
    }

    /// Invalidates permission review visibility when the terminal is resized.
    pub fn on_terminal_resize(&mut self) {
        self.reset_approval_review();
        self.approval_last_area.set(None);
    }

    /// Opens the full-screen scrollable permission review modal for the active request.
    pub fn open_permission_review_modal(&mut self) {
        if self.pending_approval().is_some() {
            self.approval_fully_shown.set(false);
            self.approval_max_scroll.set(0);
            self.active_modal = ActiveModal::PermissionReview { scroll: 0 };
        }
    }

    /// Closes the permission review modal without deciding, requiring inline visibility to be re-verified.
    pub fn close_permission_review_modal(&mut self) {
        if matches!(self.active_modal, ActiveModal::PermissionReview { .. }) {
            self.approval_fully_shown.set(false);
            self.approval_max_scroll.set(0);
            self.active_modal = ActiveModal::None;
        }
    }

    /// Advances selection to the next pending permission approval, wrapping around.
    pub fn select_next_approval(&mut self) {
        if self.pending_approvals.len() > 1 {
            self.selected_approval = (self.selected_approval + 1) % self.pending_approvals.len();
            self.reset_approval_review();
        }
    }

    /// Moves selection to the previous pending permission approval, wrapping around.
    pub fn select_prev_approval(&mut self) {
        if self.pending_approvals.len() > 1 {
            self.selected_approval = (self.selected_approval + self.pending_approvals.len() - 1)
                % self.pending_approvals.len();
            self.reset_approval_review();
        }
    }

    /// Returns `true` when the active pending approval may be accepted (`Once`).
    ///
    /// Every character of the active permission request must have been visible on screen
    /// (either fitting completely inline or scrolled to the end in `PermissionReview`).
    #[must_use]
    pub fn can_approve_pending(&self) -> bool {
        self.pending_approval().is_some() && self.approval_fully_shown.get()
    }

    /// Returns `true` when the active pending approval may be accepted for the whole session.
    #[must_use]
    pub fn can_approve_session(&self) -> bool {
        self.can_approve_pending()
            && self
                .pending_approval()
                .is_some_and(PendingApproval::allows_session)
    }

    /// Returns the current composer input buffer without clearing it.
    #[must_use]
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Returns the current composer cursor byte offset within [`Self::input`].
    #[must_use]
    pub const fn input_cursor(&self) -> usize {
        self.input_cursor
    }

    /// Appends a local system notice to the transcript.
    pub fn show_notice(&mut self, text: impl Into<String>) {
        self.push_system(text.into());
    }

    /// Returns the active overlay modal.
    #[must_use]
    pub fn active_modal(&self) -> &ActiveModal {
        &self.active_modal
    }

    /// Returns whether tool activity groups are currently expanded.
    #[must_use]
    pub fn is_tool_tree_expanded(&self) -> bool {
        self.tool_tree_expanded
    }

    /// Returns the current requested scroll offset from the bottom in wrapped lines.
    #[must_use]
    pub fn scroll_from_bottom(&self) -> u16 {
        self.scroll_from_bottom.get()
    }

    /// Returns the cached session list for the `Ctrl+B` drawer.
    #[must_use]
    pub fn sessions(&self) -> &[SessionSummary] {
        &self.sessions
    }

    /// Returns whether the Side Chat panel is currently open.
    #[must_use]
    pub const fn is_side_panel_open(&self) -> bool {
        self.side_chat.is_open()
    }

    /// Toggles visibility of the Side Chat panel.
    pub fn toggle_side_panel(&mut self) {
        self.side_chat.toggle();
    }

    /// Scrolls the Side Chat panel if it is open, otherwise the transcript.
    pub fn page_up_by(&mut self, lines: u16) {
        if self.side_chat.is_open() {
            self.side_chat.scroll_up_by(lines);
        } else {
            self.scroll_up_by(lines);
        }
    }

    /// Scrolls the Side Chat panel if it is open, otherwise the transcript.
    pub fn page_down_by(&mut self, lines: u16) {
        if self.side_chat.is_open() {
            self.side_chat.scroll_down_by(lines);
        } else {
            self.scroll_down_by(lines);
        }
    }

    /// Records which section of the next `ExtensionList` reply should be displayed.
    pub(crate) fn expect_extension_list(&mut self, section: ExtensionSection) {
        self.pending_extension_section = Some(section);
    }

    /// Clears transcript entries and pending state before switching sessions.
    pub fn reset_for_session(&mut self, session_id: Option<String>) {
        self.session_id = session_id;
        self.pending_submission = None;
        self.last_seq = 0;
        self.session_backend_known = false;
        self.model = None;
        self.acp_agent = None;
        self.account = None;
        self.reasoning_effort = None;
        if let Some(sid) = self.session_id.as_deref()
            && let Some(summary) = self.sessions.iter().find(|s| s.session_id == sid).cloned()
        {
            self.active_backend = summary.active_backend;
            self.model = summary.model;
            self.acp_agent = summary.acp_agent;
            self.account = summary.account;
            self.reasoning_effort = summary.reasoning_effort;
            self.autonomy_mode = summary.autonomy_mode;
            self.session_backend_known = true;
        }
        self.trust = None;
        self.checkpoints = None;
        if self.pending_extension_section.take().is_some() {
            self.settings.expect_stale_list();
        }
        self.settings.reset_for_session();
        self.side_chat.close();
        self.clear_transcript();
    }

    /// Drops everything that a replay from the start of the session rebuilds.
    fn clear_transcript(&mut self) {
        self.replaying = true;
        self.agent_state = "idle".to_string();
        self.model_report = None;
        self.rate_limit_notice = None;
        self.reset_turn_progress();
        self.plan_entries.clear();
        self.items.clear();
        self.side_chat.clear();
        self.streaming_assistant = false;
        self.streaming_thinking = false;
        self.tool_tree_expanded = false;
        self.pending_approvals.clear();
        self.selected_approval = 0;
        self.approval_fully_shown.set(false);
        self.input_tokens = 0;
        self.output_tokens = 0;
        self.scroll_from_bottom.set(0);
        self.transcript_follow_bottom.set(true);
        self.last_wrapped_total.set(0);
    }

    fn reset_turn_progress(&mut self) {
        self.recovery_sent = false;
        self.turn_error_items.clear();
        self.queued_messages.clear();
    }

    /// Whether the connection to the daemon is lost.
    #[must_use]
    pub const fn is_disconnected(&self) -> bool {
        self.disconnected.is_some()
    }

    /// Shows a lost connection. The conversation and the draft stay on screen.
    pub(crate) fn set_disconnected(&mut self, reason: String) {
        self.disconnected = Some(match self.daemon_stopping.take() {
            Some(stopping) => format!("The Zeal daemon stopped: {stopping}"),
            None => reason,
        });
        self.reconnecting = false;
        self.agent_state = "idle".to_string();
        self.streaming_assistant = false;
        self.streaming_thinking = false;
        self.reset_turn_progress();
        // Only the old connection could answer these.
        self.pending_approvals.clear();
        self.selected_approval = 0;
        self.outbox.clear();
        if matches!(
            self.active_modal,
            ActiveModal::PermissionReview { .. } | ActiveModal::ConfirmRetry
        ) {
            self.active_modal = ActiveModal::None;
        }
        self.restore_submission();
    }

    pub(crate) const fn set_reconnecting(&mut self) {
        self.reconnecting = true;
    }

    /// Forgets what only the old connection knew. The conversation comes again.
    pub(crate) fn connection_restored(&mut self) {
        self.disconnected = None;
        self.reconnecting = false;
        self.daemon_stopping = None;
        self.replaying = true;
    }

    /// Records a prompt that was just sent, so that it is not lost if it does not arrive.
    pub(crate) fn track_submission(&mut self, session_id: &str, content: &str) {
        self.pending_submission = Some(PendingSubmission {
            session_id: session_id.to_string(),
            content: content.to_string(),
            baseline_seq: self.last_seq,
            restored: false,
        });
    }

    /// Puts a prompt that may not have arrived back into the composer, before any text that
    /// was typed since.
    fn restore_submission(&mut self) {
        let Some(pending) = self.pending_submission.as_mut().filter(|p| !p.restored) else {
            return;
        };
        pending.restored = true;
        self.input = if self.input.trim().is_empty() {
            pending.content.clone()
        } else {
            format!("{}\n\n{}", pending.content, self.input)
        };
        self.input_cursor = self.input.len();
    }

    /// The session shows a prompt. If it is the one that was sent, it needs no copy.
    fn confirm_submission(&mut self, seq: u64, content: &str) {
        let confirmed = self.pending_submission.take_if(|pending| {
            seq > pending.baseline_seq
                && pending.content == content
                && self.session_id.as_deref() == Some(pending.session_id.as_str())
        });
        if let Some(pending) = confirmed
            && pending.restored
            && self.input == pending.content
        {
            self.take_input();
        }
    }

    /// The command that stops the running turn and what waits behind it.
    pub(crate) fn stop_turn(&self) -> Option<ClientCommand> {
        if self.agent_state == "idle" || self.is_disconnected() {
            return None;
        }
        self.session_id
            .clone()
            .map(|session_id| ClientCommand::CancelTurn { session_id })
    }

    /// The failure at the end of the conversation, while the user can act on it.
    fn actionable_recovery(&self) -> Option<&FailedTurn> {
        if self.agent_state != "idle"
            || self.replaying
            || self.recovery_sent
            || self.is_disconnected()
        {
            return None;
        }
        self.items
            .iter()
            .rev()
            .find(|item| !matches!(item, TranscriptItem::System(_)))
            .and_then(|item| match item {
                TranscriptItem::Recovery(failed) => Some(failed.as_ref()),
                _ => None,
            })
    }

    /// Retries the failed turn, or asks first if that can repeat what its tools did.
    pub(crate) fn retry_turn(&mut self) -> Option<ClientCommand> {
        match self.actionable_recovery() {
            None => {
                self.show_notice("There is no failed or stopped message to retry.");
                None
            }
            Some(failed) if failed.had_side_effects => {
                self.active_modal = ActiveModal::ConfirmRetry;
                None
            }
            Some(_) => self.confirm_retry_turn(),
        }
    }

    pub(crate) fn confirm_retry_turn(&mut self) -> Option<ClientCommand> {
        self.active_modal = ActiveModal::None;
        let session_id = self.session_id.clone()?;
        let turn_seq = self.actionable_recovery()?.turn_seq;
        self.recovery_sent = true;
        Some(ClientCommand::RetryTurn {
            session_id,
            turn_seq,
        })
    }

    /// Asks the agent to go on from where the failed turn ended.
    pub(crate) fn continue_turn(&mut self) -> Option<ClientCommand> {
        self.active_modal = ActiveModal::None;
        let session_id = self.session_id.clone()?;
        let Some(failed) = self.actionable_recovery() else {
            self.show_notice("There is no failed or stopped response to continue.");
            return None;
        };
        let content = continue_prompt(failed.ambiguous_tools, &failed.affected_tools);
        self.recovery_sent = true;
        Some(ClientCommand::SendPrompt {
            session_id,
            content,
        })
    }

    /// Whether the screen shows a time that runs down.
    pub(crate) fn shows_countdown(&self) -> bool {
        self.actionable_recovery()
            .and_then(|failed| failed.reset_at_unix)
            .is_some_and(|reset| reset > unix_now())
    }

    /// Takes the commands that received events made necessary.
    pub fn take_commands(&mut self) -> Vec<ClientCommand> {
        std::mem::take(&mut self.outbox)
    }

    /// Asks for the current trust status and opens the review when it arrives.
    pub fn request_trust_review(&mut self) {
        self.trust_requested = true;
        self.query_trust();
    }

    fn query_trust(&mut self) {
        if let Some(session_id) = self.session_id.clone() {
            self.outbox.push(ClientCommand::GetWorkspaceTrust {
                workspace: WorkspaceRef::Session { session_id },
            });
        }
    }

    /// Command that trusts exactly the content under review. `None` until all of it
    /// has been on screen, or if there is nothing to trust.
    #[must_use]
    pub fn grant_command(&self) -> Option<ClientCommand> {
        if !self.trust_fully_shown.get() {
            return None;
        }
        Some(ClientCommand::TrustWorkspace {
            workspace: WorkspaceRef::Session {
                session_id: self.session_id.clone()?,
            },
            bundle_sha256: self.trust.as_ref()?.grantable_sha256()?.to_string(),
        })
    }

    /// Closes the review; the workspace stays as it is.
    pub fn dismiss_trust_review(&mut self) {
        self.dismissed_trust = self.trust.clone();
        self.close_modal();
    }

    /// Handles the reply to a trust command, which is sent to this client only.
    fn apply_trust_status(&mut self, review: TrustReview) {
        let restricted = review.state.is_restricted();
        let was_restricted = self.trust.as_ref().is_some_and(|t| t.state.is_restricted());
        let requested = std::mem::take(&mut self.trust_requested);
        let dismissed = self.dismissed_trust.as_ref() == Some(&review);
        let state = review.state;
        if self.trust.as_ref() != Some(&review) {
            // Reading the old content does not count for the new one.
            self.trust_fully_shown.set(false);
        }
        self.trust = Some(review);

        if requested && state == WorkspaceTrustState::NotRequired {
            self.push_system("this workspace has no project configuration".to_string());
        } else if requested || (restricted && !dismissed && self.active_modal == ActiveModal::None)
        {
            self.trust_fully_shown.set(false);
            self.active_modal = ActiveModal::Trust { scroll: 0 };
        } else if was_restricted && !restricted {
            if matches!(self.active_modal, ActiveModal::Trust { .. }) {
                self.close_modal();
            }
            self.push_system(
                "project configuration trusted; it applies from the next turn".to_string(),
            );
        }
    }

    /// Opens the `Ctrl+B` Sessions overlay modal.
    pub fn open_sessions_modal(&mut self) {
        self.active_modal = ActiveModal::Sessions { selected: 0 };
    }

    /// Opens the `Ctrl+P` Mode / Backend overlay modal.
    pub fn open_model_mode_modal(&mut self) {
        self.startup_guidance_notice = None;
        self.active_modal = ActiveModal::ModelMode { selected: 0 };
    }

    /// Dismisses the `Ctrl+P` Mode / Backend modal and clears any guidance banner.
    pub fn dismiss_model_mode_modal(&mut self) {
        self.startup_guidance_notice = None;
        self.close_modal();
    }

    /// The badge of a CLI choice that cannot run a turn until the user signs
    /// in. It stays selectable, because `/login` works from there.
    fn sign_in_problem(&self, option: &ModelModeOption) -> Option<&'static str> {
        let ModelModeOption::SetBackend(backend) = option else {
            return None;
        };
        let entry = self
            .provider_health
            .iter()
            .find(|e| e.backend == *backend && e.acp_agent.is_none() && e.llm_provider.is_none())?;
        let sign_in = match self.account_for(*backend) {
            Some(dir) => entry
                .named_accounts
                .iter()
                .find(|account| account.dir == dir)
                .and_then(|account| account.sign_in),
            None => entry.sign_in,
        };
        match sign_in? {
            CliSignIn::SignedOut => Some(" [signed out]"),
            CliSignIn::Expired => Some(" [sign-in needed]"),
            CliSignIn::SignedIn { .. } | CliSignIn::Unknown => None,
        }
    }

    /// Builds the ordered list of rows shown in `Ctrl+P`, expanding the Native entry
    /// per configured provider key when key statuses are known.
    pub(crate) fn model_mode_choices(&self) -> Vec<ModelModeChoice> {
        let mut choices = Vec::new();
        let default_model = self
            .parsed_settings_config()
            .map(|cfg| cfg.llm.default_model);
        let explicit_model = zeal_protocol::explicit_model(self.model.as_deref());
        // What a native turn runs: the session's model, else the config default.
        let effective_model =
            explicit_model.or_else(|| zeal_protocol::explicit_model(default_model.as_deref()));
        let active_native_provider = effective_model.map(|m| parse_provider_and_model(m).0);
        let configured_providers = self.configured_native_providers();
        let mut seen_acp: Vec<&str> = Vec::new();

        for opt in MODEL_MODE_OPTIONS {
            match opt {
                ModelModeOption::SetAutonomy(mode) => {
                    choices.push(ModelModeChoice {
                        option: opt.clone(),
                        label: opt.label().to_string(),
                        model: None,
                        acp_agent: None,
                        available: None,
                        is_active: self.autonomy_mode == *mode,
                        off: false,
                    });
                }
                ModelModeOption::SetBackend(BackendKind::Native) => {
                    if self.settings_loaded && !configured_providers.is_empty() {
                        let custom = effective_model.filter(|m| {
                            let (provider, name) = parse_provider_and_model(m);
                            self.active_backend == BackendKind::Native
                                && !(configured_providers.contains(&provider)
                                    && parse_provider_and_model(canonical_native_model(provider))
                                        .1
                                        .eq_ignore_ascii_case(&name))
                        });
                        let is_custom_native = custom.is_some();
                        if let Some(custom) = custom {
                            let source = if explicit_model.is_some() {
                                ""
                            } else {
                                ", config default"
                            };
                            choices.push(ModelModeChoice {
                                option: ModelModeOption::SetBackend(BackendKind::Native),
                                label: format!(
                                    "Backend: Native ({}{source})",
                                    escape_untrusted(custom)
                                ),
                                // The config default stays unpinned.
                                model: explicit_model.map(str::to_string),
                                acp_agent: None,
                                available: self.is_backend_available(
                                    BackendKind::Native,
                                    None,
                                    Some(custom),
                                ),
                                is_active: true,
                                off: false,
                            });
                        }
                        for provider in &configured_providers {
                            let model = canonical_native_model(*provider);
                            let listed = self
                                .listed_models(BackendKind::Native, Some(*provider))
                                .is_some_and(|(models, _)| models.iter().any(|m| m.id == model));
                            let suggested = if listed { "" } else { " (suggested)" };
                            choices.push(ModelModeChoice {
                                option: ModelModeOption::SetBackend(BackendKind::Native),
                                label: format!(
                                    "Backend: Native ({} — {model}){suggested}",
                                    provider_display_name(*provider)
                                ),
                                model: Some(model.to_string()),
                                acp_agent: None,
                                available: Some(true),
                                is_active: !is_custom_native
                                    && self.active_backend == BackendKind::Native
                                    && active_native_provider == Some(*provider),
                                off: false,
                            });
                            self.push_listed_models(
                                &mut choices,
                                opt,
                                BackendKind::Native,
                                Some(*provider),
                                Some(true),
                            );
                        }
                    } else if self.active_backend == BackendKind::Native
                        && let Some(custom) = explicit_model
                    {
                        choices.push(ModelModeChoice {
                            option: opt.clone(),
                            label: format!("Backend: Native ({})", escape_untrusted(custom)),
                            model: Some(custom.to_string()),
                            acp_agent: None,
                            available: self.is_backend_available(BackendKind::Native, None, None),
                            is_active: true,
                            off: false,
                        });
                        choices.push(ModelModeChoice {
                            option: opt.clone(),
                            label: opt.label().to_string(),
                            model: None,
                            acp_agent: None,
                            available: self.is_backend_available(BackendKind::Native, None, None),
                            is_active: false,
                            off: false,
                        });
                    } else {
                        choices.push(ModelModeChoice {
                            option: opt.clone(),
                            label: opt.label().to_string(),
                            model: None,
                            acp_agent: None,
                            available: self.is_backend_available(BackendKind::Native, None, None),
                            is_active: self.active_backend == BackendKind::Native,
                            off: false,
                        });
                    }
                }
                ModelModeOption::SetBackend(backend) => {
                    let available = self.is_backend_available(*backend, None, None);
                    if self.active_backend == *backend
                        && let Some(explicit) = zeal_protocol::explicit_model(self.model.as_deref())
                    {
                        choices.push(ModelModeChoice {
                            option: opt.clone(),
                            label: format!("{} ({})", opt.label(), escape_untrusted(explicit)),
                            model: Some(explicit.to_string()),
                            acp_agent: None,
                            available,
                            is_active: true,
                            off: false,
                        });
                        choices.push(ModelModeChoice {
                            option: opt.clone(),
                            label: format!("{} (provider default)", opt.label()),
                            model: None,
                            acp_agent: None,
                            available,
                            is_active: false,
                            off: false,
                        });
                    } else {
                        choices.push(ModelModeChoice {
                            option: opt.clone(),
                            label: opt.label().to_string(),
                            model: None,
                            acp_agent: None,
                            available,
                            is_active: self.active_backend == *backend,
                            off: false,
                        });
                    }
                    self.push_listed_models(&mut choices, opt, *backend, None, available);
                }
                ModelModeOption::SetAcpAgent(agent) => {
                    seen_acp.push(agent);
                    choices.push(ModelModeChoice {
                        option: opt.clone(),
                        label: opt.label().to_string(),
                        model: None,
                        acp_agent: Some((*agent).to_string()),
                        available: self.is_backend_available(BackendKind::Acp, Some(agent), None),
                        is_active: self.active_backend == BackendKind::Acp
                            && self.acp_agent.as_deref() == Some(*agent),
                        off: false,
                    });
                }
            }
        }

        // Append any available custom ACP agents not in the built-in presets.
        for entry in &self.available_backends {
            if entry.backend == BackendKind::Acp
                && entry.available
                && let Some(agent) = entry.acp_agent.as_deref().filter(|s| !s.trim().is_empty())
                && !seen_acp.contains(&agent)
            {
                choices.push(ModelModeChoice {
                    option: ModelModeOption::SetAcpAgent("custom"),
                    label: format!("ACP: {agent}"),
                    model: None,
                    acp_agent: Some(agent.to_string()),
                    available: Some(true),
                    is_active: self.active_backend == BackendKind::Acp
                        && self.acp_agent.as_deref() == Some(agent),
                    off: false,
                });
            }
        }

        for choice in &mut choices {
            let backend = match choice.option {
                ModelModeOption::SetAutonomy(_) => continue,
                ModelModeOption::SetBackend(backend) => backend,
                ModelModeOption::SetAcpAgent(_) => BackendKind::Acp,
            };
            // The plain Native row without a model stands for the config default.
            if self
                .off_provider(
                    backend,
                    choice.model.as_deref(),
                    choice.acp_agent.as_deref(),
                )
                .is_some()
            {
                choice.off = true;
                choice.label.push_str(" (off)");
            }
        }

        choices
    }

    /// The models a CLI, or the API connection of `provider`, listed, and a note on
    /// their age.
    fn listed_models(
        &self,
        backend: BackendKind,
        provider: Option<LlmProviderKind>,
    ) -> Option<(&[AdvertisedModel], &'static str)> {
        let account = self.account_for(backend);
        let entry = self
            .provider_models
            .iter()
            .find(|p| p.backend == backend && p.llm_provider == provider && p.account == account)?;
        match &entry.catalog {
            ModelCatalog::Live { models } => Some((models, "")),
            ModelCatalog::Stale { models } => Some((models, " (may be out of date)")),
            ModelCatalog::Empty | ModelCatalog::Unsupported | ModelCatalog::Failed => None,
        }
    }

    /// One row for each listed model.
    fn push_listed_models(
        &self,
        choices: &mut Vec<ModelModeChoice>,
        option: &ModelModeOption,
        backend: BackendKind,
        provider: Option<LlmProviderKind>,
        available: Option<bool>,
    ) {
        let Some((models, age)) = self.listed_models(backend, provider) else {
            return;
        };
        let active = (self.active_backend == backend)
            .then(|| zeal_protocol::explicit_model(self.model.as_deref()))
            .flatten();
        for model in models {
            // An API model already has its own row if it is active or the suggestion.
            let has_row = match provider {
                None => Some(model.id.as_str()) == active,
                Some(provider) => active
                    .into_iter()
                    .chain([canonical_native_model(provider)])
                    .any(|id| parse_provider_and_model(id) == parse_provider_and_model(&model.id)),
            };
            if has_row {
                continue;
            }
            let name = escape_untrusted(&model.display_name);
            choices.push(ModelModeChoice {
                option: option.clone(),
                label: match provider {
                    None => format!("{}: {name}{age}", option.label()),
                    Some(provider) => format!(
                        "Backend: Native ({} — {name}){age}",
                        provider_display_name(provider)
                    ),
                },
                model: Some(model.id.clone()),
                acp_agent: None,
                available,
                is_active: false,
                off: false,
            });
        }
    }

    /// Replaces the model lists. An open `Ctrl+P` keeps its row selected.
    fn set_provider_models(&mut self, providers: Vec<ProviderModels>) {
        let ActiveModal::ModelMode { selected } = self.active_modal else {
            self.provider_models = providers;
            return;
        };
        let previous = self.model_mode_choices().into_iter().nth(selected);
        self.provider_models = providers;
        let choices = self.model_mode_choices();
        let found = previous.and_then(|old| {
            choices.iter().position(|c| {
                c.option == old.option && c.model == old.model && c.acp_agent == old.acp_agent
            })
        });
        self.active_modal = ActiveModal::ModelMode {
            selected: found.unwrap_or_else(|| selected.min(choices.len().saturating_sub(1))),
        };
    }

    /// The turned-off provider that this route would use, if any.
    fn off_provider(
        &self,
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> Option<ProviderId> {
        self.parsed_settings_config()?
            .off_provider(backend, model, acp_agent)
    }

    fn has_history(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item, TranscriptItem::User { .. }))
    }

    /// Applies the selected `Ctrl+P` item. When `remember_default` is `true`, only
    /// backend/ACP items act and they also queue an `UpdateSettings` command.
    pub(crate) fn apply_model_mode_choice(
        &mut self,
        selected: usize,
        remember_default: bool,
    ) -> Option<ClientCommand> {
        let choice = self.model_mode_choices().into_iter().nth(selected)?;
        match choice.option {
            ModelModeOption::SetAutonomy(mode) => {
                if remember_default {
                    return None;
                }
                let sid = self.session_id.clone()?;
                self.dismiss_model_mode_modal();
                Some(ClientCommand::SetAutonomyMode {
                    session_id: sid,
                    mode,
                })
            }
            ModelModeOption::SetBackend(backend) => {
                self.dismiss_model_mode_modal();
                self.switch_backend_command(backend, choice.model, None, remember_default)
            }
            ModelModeOption::SetAcpAgent(_) => {
                self.dismiss_model_mode_modal();
                self.switch_backend_command(
                    BackendKind::Acp,
                    None,
                    choice.acp_agent,
                    remember_default,
                )
            }
        }
    }

    /// The account that the chat would use on `backend`: its own on its own agent,
    /// otherwise the default account.
    pub(crate) fn account_for(&self, backend: BackendKind) -> Option<String> {
        self.account
            .clone()
            .filter(|_| backend == self.active_backend)
    }

    /// The chat's reasoning effort, if it still applies on the target: the route the chat
    /// is already on, or a model that lists it. A switch that sends none clears it.
    pub(crate) fn effort_for(
        &self,
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> Option<String> {
        let effort = self.reasoning_effort.as_ref()?;
        let model = zeal_protocol::explicit_model(model);
        let same_route = backend == self.active_backend
            && model == zeal_protocol::explicit_model(self.model.as_deref())
            && (backend != BackendKind::Acp || acp_agent == self.acp_agent.as_deref());
        if same_route {
            return Some(effort.clone());
        }
        let native = model
            .filter(|_| backend == BackendKind::Native)
            .map(parse_provider_and_model);
        let provider = native.as_ref().map(|(provider, _)| *provider);
        let (models, _) = self.listed_models(backend, provider)?;
        // Without a model, the CLI picks one, so any entry counts, as in the daemon.
        models
            .iter()
            .filter(|listed| match (&native, model) {
                (Some(native), _) => parse_provider_and_model(&listed.id) == *native,
                (None, Some(model)) => listed.id == model,
                (None, None) => true,
            })
            .flat_map(|listed| &listed.reasoning_efforts)
            .any(|level| level.eq_ignore_ascii_case(effort))
            .then(|| effort.clone())
    }

    /// The name of the chat's account, or its folder if it is no longer set up.
    fn account_label(&self) -> Option<String> {
        let dir = self.account.as_deref()?;
        let name = self.parsed_settings_config().and_then(|config| {
            config
                .accounts
                .name_for_dir(self.active_backend, dir)
                .map(str::to_string)
        });
        Some(escape_untrusted(name.as_deref().unwrap_or(dir)).to_string())
    }

    /// The model that survives `/backend`: naming the active backend again keeps it.
    pub(crate) fn model_kept_by(
        &self,
        backend: BackendKind,
        acp_agent: Option<&str>,
    ) -> Option<String> {
        let same_target = backend == self.active_backend
            && (backend != BackendKind::Acp || acp_agent == self.acp_agent.as_deref());
        same_target.then(|| self.model.clone()).flatten()
    }

    /// Builds the command that changes the backend of the current session. A conversation
    /// that has begun is handed over to another provider. It optionally
    /// queues an `UpdateSettings` command persisting the selection as the default.
    pub(crate) fn switch_backend_command(
        &mut self,
        backend: BackendKind,
        model: Option<String>,
        acp_agent: Option<String>,
        remember_default: bool,
    ) -> Option<ClientCommand> {
        let sid = self.session_id.clone()?;
        let resolved_model = if backend == BackendKind::Native && model.is_none() {
            let off = self.off_provider(backend, None, None);
            let keeps = off.is_some()
                && self.has_history()
                && self.active_backend == backend
                && self.off_provider(backend, self.model.as_deref(), None) == off;
            match off {
                Some(off) if !keeps => {
                    let label = escape_untrusted(&off.label());
                    let Some(model) = self.resolve_native_model_for_switch() else {
                        self.push_system(format!(
                            "{label} is turned off for new chats and no other direct API has a \
                             key. Set a key, or turn it on in Settings."
                        ));
                        return None;
                    };
                    self.push_system(format!("{label} is turned off, so this uses {model}."));
                    Some(model)
                }
                Some(_) => None,
                None => self.resolve_native_model_for_switch(),
            }
        } else {
            model
        };
        // A chat with messages may keep the provider it has, as the daemon allows.
        if let Some(off) =
            self.off_provider(backend, resolved_model.as_deref(), acp_agent.as_deref())
        {
            let current = self.parsed_settings_config().and_then(|config| {
                ProviderId::for_route(
                    self.active_backend,
                    self.model.as_deref(),
                    self.acp_agent.as_deref(),
                    &config,
                )
            });
            if !self.has_history() || current.as_ref() != Some(&off) {
                self.push_system(escape_untrusted(&off.off_reason()));
                return None;
            }
        }
        if remember_default {
            self.queue_default_backend_update(
                backend,
                resolved_model.as_deref(),
                acp_agent.as_deref(),
            );
        }
        let effort = self.effort_for(backend, resolved_model.as_deref(), acp_agent.as_deref());
        if self.has_history() && (backend != self.active_backend || acp_agent != self.acp_agent) {
            // Another provider knows nothing of the conversation without a handoff.
            return Some(ClientCommand::SwitchBackend {
                session_id: sid,
                target_backend: backend,
                target_model: resolved_model,
                target_acp_agent: acp_agent,
                target_reasoning_effort: effort,
                reason: Some("manual handoff".to_string()),
                target_account: None,
            });
        }
        Some(ClientCommand::SetSessionBackend {
            session_id: sid,
            backend,
            model: resolved_model,
            acp_agent,
            reasoning_effort: effort,
        })
    }

    fn queue_default_backend_update(
        &mut self,
        backend: BackendKind,
        default_model: Option<&str>,
        default_acp_agent: Option<&str>,
    ) {
        let base = self
            .settings_raw_toml
            .as_ref()
            .map_or("", SecretText::expose);
        match set_default_backend_toml(base, backend, default_model, default_acp_agent) {
            Ok(updated) => {
                self.outbox.push(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: self.settings_sha256.clone(),
                });
            }
            Err(err) => {
                self.push_system(format!(
                    "switched backend for this session; could not save default in config.toml: {err}"
                ));
            }
        }
    }

    fn parsed_settings_config(&self) -> Option<ZealConfig> {
        let raw = self.settings_raw_toml.as_ref()?;
        ZealConfig::parse(Path::new("config.toml"), raw.expose()).ok()
    }

    fn configured_native_providers(&self) -> Vec<LlmProviderKind> {
        self.provider_keys
            .iter()
            .filter(|k| k.source != ApiKeySource::None)
            .map(|k| k.provider)
            .collect()
    }

    fn resolve_native_model_for_switch(&self) -> Option<String> {
        let mut configured = self.configured_native_providers();
        if let Some(config) = self.parsed_settings_config() {
            configured.retain(|p| config.providers.is_enabled(&ProviderId::Native(*p)));
        }
        if configured.is_empty() {
            return None;
        }
        let default_model = self
            .parsed_settings_config()
            .map(|cfg| cfg.llm.default_model)
            .unwrap_or_else(|| ZealConfig::default().llm.default_model);
        let default_provider = parse_provider_and_model(&default_model).0;
        if configured.contains(&default_provider) {
            None
        } else {
            Some(canonical_native_model(configured[0]).to_string())
        }
    }

    fn is_backend_available(
        &self,
        backend: BackendKind,
        acp_agent: Option<&str>,
        model: Option<&str>,
    ) -> Option<bool> {
        if !self.settings_loaded {
            return None;
        }
        match backend {
            BackendKind::Echo => Some(true),
            BackendKind::Claude | BackendKind::Codex => self
                .available_backends
                .iter()
                .find(|entry| entry.backend == backend)
                .map(|entry| entry.available),
            BackendKind::Acp => {
                if let Some(agent) = acp_agent {
                    self.available_backends
                        .iter()
                        .find(|entry| {
                            entry.backend == BackendKind::Acp
                                && entry.acp_agent.as_deref() == Some(agent)
                        })
                        .map(|entry| entry.available)
                } else {
                    let configured = self.parsed_settings_config().map(|c| c.acp.default_agent);
                    if let Some(agent) = configured.as_deref()
                        && let Some(entry) = self.available_backends.iter().find(|entry| {
                            entry.backend == BackendKind::Acp
                                && entry.acp_agent.as_deref() == Some(agent)
                        })
                    {
                        return Some(entry.available);
                    }
                    let acp_entries: Vec<&BackendAvailability> = self
                        .available_backends
                        .iter()
                        .filter(|entry| entry.backend == BackendKind::Acp)
                        .collect();
                    if acp_entries.is_empty() {
                        None
                    } else {
                        Some(acp_entries.iter().any(|entry| entry.available))
                    }
                }
            }
            BackendKind::Native => {
                if self.provider_keys.is_empty() {
                    return None;
                }
                let raw_model = model
                    .map(str::to_string)
                    .or_else(|| {
                        self.parsed_settings_config()
                            .map(|cfg| cfg.llm.default_model)
                    })
                    .unwrap_or_else(|| ZealConfig::default().llm.default_model);
                let provider = parse_provider_and_model(&raw_model).0;
                Some(
                    self.provider_keys
                        .iter()
                        .any(|k| k.provider == provider && k.source != ApiKeySource::None),
                )
            }
        }
    }

    fn apply_settings_state(
        &mut self,
        raw_toml: &SecretText,
        sha256: &str,
        provider_keys: &[ProviderKeyStatus],
        available_backends: &[BackendAvailability],
        problem: Option<&str>,
    ) {
        self.apply_tui_personalization(raw_toml, problem);
        self.settings_raw_toml = Some(raw_toml.clone());
        self.settings_sha256 = Some(sha256.to_string());
        self.provider_keys = provider_keys.to_vec();
        self.available_backends = available_backends.to_vec();
        self.settings_loaded = true;

        if problem.is_none()
            && !self.explicit_backend
            && !self.session_backend_known
            && let Ok(config) = ZealConfig::parse(Path::new("config.toml"), raw_toml.expose())
            && let Some(default_backend) = config.routing.default_backend
        {
            self.active_backend = default_backend;
            if default_backend == BackendKind::Acp && self.acp_agent.is_none() {
                self.acp_agent = Some(config.acp.default_agent);
            }
        }

        self.maybe_run_startup_guidance();
    }

    fn maybe_run_startup_guidance(&mut self) {
        if self.explicit_backend || self.startup_guidance_checked || !self.settings_loaded {
            return;
        }
        if self.session_id.is_none() {
            return;
        }
        let available = self.is_backend_available(
            self.active_backend,
            self.acp_agent.as_deref(),
            self.model.as_deref(),
        );
        let off = !self.has_history()
            && self
                .off_provider(
                    self.active_backend,
                    self.model.as_deref(),
                    self.acp_agent.as_deref(),
                )
                .is_some();
        if !off && available != Some(false) {
            if available == Some(true) {
                self.startup_guidance_checked = true;
            }
            return;
        }
        let problem = if off {
            "is turned off for new chats"
        } else {
            "is not available on this machine"
        };

        self.startup_guidance_checked = true;
        let unavailable_label = if self.active_backend == BackendKind::Acp {
            match self.acp_agent.as_deref() {
                Some(agent) => format!("acp:{agent}"),
                None => "acp".to_string(),
            }
        } else {
            self.active_backend.as_str().to_string()
        };

        let choices = self.model_mode_choices();
        let usable: Vec<(usize, &ModelModeChoice)> = choices
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.available == Some(true)
                    && self.sign_in_problem(&c.option).is_none()
                    && !c.off
                    // Listed CLI models would repeat their backend in this summary.
                    && !(c.model.is_some()
                        && matches!(
                            c.option,
                            ModelModeOption::SetBackend(BackendKind::Claude | BackendKind::Codex)
                        ))
                    && !matches!(
                        c.option,
                        ModelModeOption::SetAutonomy(_)
                            | ModelModeOption::SetBackend(BackendKind::Echo)
                    )
            })
            .collect();

        if let Some((first_idx, _)) = usable.first() {
            let names: Vec<String> = usable
                .iter()
                .map(|(_, c)| {
                    c.label
                        .strip_prefix("Backend: ")
                        .unwrap_or(&c.label)
                        .to_string()
                })
                .collect();
            self.push_system(format!(
                "default backend '{unavailable_label}' {problem}.\n\
                 Available backends: {}.\n\
                 Pick one below (Enter: use for this session, d: use & remember as default, Esc: dismiss), or use Ctrl+P / `/backend <name> [--default]`.",
                names.join(", ")
            ));
            if self.active_modal == ActiveModal::None {
                self.startup_guidance_notice = Some(format!(
                    "'{unavailable_label}' {problem} — choose a backend"
                ));
                self.active_modal = ActiveModal::ModelMode {
                    selected: *first_idx,
                };
            }
        } else {
            self.push_system(format!(
                "default backend '{unavailable_label}' {problem}, and no alternative backend or API key is configured.\n\
                 Configure a provider to start:\n\
                   - API key: `zeal auth set-key anthropic|openai|gemini`, or set ANTHROPIC_API_KEY / OPENAI_API_KEY / GEMINI_API_KEY, or press Ctrl+, -> Config\n\
                   - External CLI: install Claude Code (`claude`) or Codex CLI (`codex`)\n\
                   - Check readiness: `zeal health`\n\
                   - Launch directly: `zeal --backend <claude|codex|native|acp|echo>`"
            ));
        }
    }

    /// Opens the `Ctrl+H` Backend Handoff overlay modal.
    pub fn open_handoff_modal(&mut self) {
        self.active_modal = ActiveModal::Handoff { selected: 0 };
    }

    /// Opens the `F1` / `/help` keyboard and command help overlay modal.
    pub fn open_help_modal(&mut self) {
        self.active_modal = ActiveModal::Help { scroll: 0 };
    }

    /// Opens the `/tools` / `Alt+O` individual tool call inspector modal.
    pub fn open_tool_inspector(&mut self) {
        let count = self.all_tool_calls().len();
        self.active_modal = ActiveModal::ToolInspector {
            selected: count.saturating_sub(1),
            detail_scroll: 0,
        };
    }

    /// Starts a guided provider sign-in flow and opens the login modal.
    pub fn start_provider_login(
        &mut self,
        backend: BackendKind,
        method: zeal_protocol::ProviderLoginMethod,
        account: Option<(String, String)>,
    ) -> ClientCommand {
        let cmd =
            self.provider_login
                .begin_login(backend, method, self.session_id.clone(), account);
        self.active_modal = ActiveModal::ProviderLogin;
        cmd
    }

    /// Whether a sign-in or sign-out of another account of `backend` still runs. Core
    /// allows one per CLI, and its updates must not pass for the account just named.
    pub(crate) fn login_runs_for_another_account(
        &self,
        backend: BackendKind,
        account: Option<&(String, String)>,
    ) -> bool {
        self.provider_login.active_login_id().is_some()
            && self.provider_login.status.as_ref().is_some_and(|status| {
                status.backend == backend && status.account.as_ref() != account.map(|(dir, _)| dir)
            })
    }

    /// Folder and name of the account called `name`. `None` and `default` are the
    /// default account. Says so and returns `Err` for an unknown name.
    pub(crate) fn account_named(
        &mut self,
        backend: BackendKind,
        name: Option<&str>,
    ) -> Result<Option<(String, String)>, ()> {
        let Some(name) = name.filter(|name| !name.eq_ignore_ascii_case("default")) else {
            return Ok(None);
        };
        let dir = self.parsed_settings_config().and_then(|config| {
            config
                .accounts
                .dir_for_name(backend, name)
                .map(|dir| dir.to_string_lossy().into_owned())
        });
        match dir {
            Some(dir) => Ok(Some((dir, escape_untrusted(name).to_string()))),
            None => {
                self.push_system(format!(
                    "No {} account is named \"{}\". /account lists them.",
                    backend.as_str(),
                    escape_untrusted(name)
                ));
                Err(())
            }
        }
    }

    /// Runs `/account`: lists, switches, adds or removes CLI accounts.
    pub(crate) fn run_account_command(&mut self, command: AccountCommand) -> Option<ClientCommand> {
        match command {
            AccountCommand::List => {
                self.list_accounts();
                None
            }
            AccountCommand::Switch(name) => {
                let backend = self.active_backend;
                if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
                    self.show_notice("Accounts apply to Claude Code and Codex chats.");
                    return None;
                }
                let account = self.account_named(backend, Some(&name)).ok()?;
                let dir = account.as_ref().map(|(dir, _)| dir.clone());
                if dir == self.account {
                    self.show_notice("This chat already uses that account.");
                    return None;
                }
                let session_id = self.session_id.clone()?;
                let name = account.map_or_else(|| "the default account".to_string(), |(_, n)| n);
                self.push_system(format!(
                    "Switching to {name}. This chat continues there with a summary. The session of \
                     the current account stays in its folder."
                ));
                Some(ClientCommand::SwitchBackend {
                    session_id,
                    target_backend: backend,
                    target_model: self.model.clone(),
                    target_acp_agent: None,
                    target_reasoning_effort: self.effort_for(backend, self.model.as_deref(), None),
                    reason: Some("Switched account".to_string()),
                    target_account: dir,
                })
            }
            AccountCommand::Add {
                backend,
                name,
                folder,
            } => {
                let Some(raw) = self.settings_raw_toml.as_ref().map(SecretText::expose) else {
                    self.show_notice("Settings are not loaded yet.");
                    return None;
                };
                let updated = add_account_toml(raw, backend, &name, &folder);
                let shown = account_folder(backend, &name, &folder)
                    .map(|dir| escape_untrusted(&dir.to_string_lossy()).to_string())
                    .unwrap_or_default();
                let name = escape_untrusted(&name).to_string();
                self.save_accounts(
                    updated,
                    format!(
                        "Adding account {name} in {shown}. It has its own settings, instructions, \
                         plugins and history. Then run /login {} {name}.",
                        backend.as_str()
                    ),
                )
            }
            AccountCommand::Remove { backend, name } => {
                self.account_named(backend, Some(&name)).ok()??;
                let raw = self.settings_raw_toml.as_ref()?.expose();
                let updated = set_account_toml(raw, backend, &name, None);
                let name = escape_untrusted(&name).to_string();
                self.save_accounts(
                    updated,
                    format!(
                        "Removing account {name}. Its folder, sign-in and chats stay. Chats that use \
                         it cannot continue until you add the folder again or switch them. To sign \
                         out too, add it again and run /logout."
                    ),
                )
            }
        }
    }

    fn save_accounts(
        &mut self,
        updated: Result<String, String>,
        notice: String,
    ) -> Option<ClientCommand> {
        match updated {
            Ok(updated) => {
                self.push_system(notice);
                Some(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: self.settings_sha256.clone(),
                })
            }
            Err(err) => {
                self.push_system(escape_untrusted(&err).to_string());
                None
            }
        }
    }

    fn list_accounts(&mut self) {
        let Some(config) = self.parsed_settings_config() else {
            self.show_notice("Settings are not loaded yet.");
            return;
        };
        let mut lines = Vec::new();
        for (backend, label) in [
            (BackendKind::Claude, "Claude Code"),
            (BackendKind::Codex, "Codex"),
        ] {
            let own = (backend == self.active_backend).then_some(self.account.as_deref());
            let mark = |used: bool| if used { " (this chat)" } else { "" };
            lines.push(format!("{label} accounts:"));
            lines.push(format!("  default{}", mark(own == Some(None))));
            for (name, dir) in config.accounts.for_backend(backend).into_iter().flatten() {
                let dir = dir.to_string_lossy();
                lines.push(format!(
                    "  {}  {}{}",
                    escape_untrusted(name),
                    escape_untrusted(&dir),
                    mark(own == Some(Some(&dir)))
                ));
            }
        }
        lines.push(
            "/account <name|default> switches this chat. /login and /logout take an account name. \
             /account add|remove <claude|codex> <name>. Removing keeps folders, sign-ins and chats."
                .to_string(),
        );
        self.push_system(lines.join("\n"));
    }

    /// Opens the sign-out confirmation in the provider login modal.
    pub fn open_provider_logout_confirm(
        &mut self,
        backend: BackendKind,
        account: Option<(String, String)>,
    ) {
        // The confirmation would open hidden and wait for a stray `y`.
        if !self.pending_approvals.is_empty() {
            self.show_notice("Answer the permission request first, then run /logout again.");
            return;
        }
        self.provider_login.begin_sign_out_confirm(backend, account);
        self.active_modal = ActiveModal::ProviderLogin;
    }

    /// Confirms an open sign-out prompt and returns the `SignOutProvider` command.
    pub fn confirm_provider_logout(&mut self) -> Option<ClientCommand> {
        self.provider_login
            .confirm_sign_out(self.session_id.clone())
    }

    /// Cancels an open sign-out prompt and closes the modal.
    pub fn cancel_provider_logout_confirm(&mut self) {
        self.provider_login.cancel_sign_out_confirm();
        if matches!(self.active_modal, ActiveModal::ProviderLogin) {
            self.active_modal = ActiveModal::None;
        }
    }

    /// Returns `true` when the provider login modal is currently asking to confirm sign-out.
    #[must_use]
    pub fn is_confirming_provider_logout(&self) -> bool {
        self.provider_login.confirm_sign_out.is_some()
    }

    /// Requests the login URL again so the user can open it in a browser.
    pub fn request_provider_login_open(&mut self) -> Option<ClientCommand> {
        self.provider_login.request_open()
    }

    /// Cancels any active provider login.
    pub fn cancel_provider_login(&mut self) -> Option<ClientCommand> {
        self.provider_login.request_cancel()
    }

    /// Retries a finished provider login with the same backend and method.
    pub fn retry_provider_login(&mut self) -> Option<ClientCommand> {
        self.provider_login.request_retry(self.session_id.clone())
    }

    /// Takes a pending URL to open in the OS browser, dropping it from state.
    pub fn take_pending_open_url(&mut self) -> Option<SecretText> {
        self.provider_login.take_pending_open_url()
    }

    /// Records that launching the OS browser failed so the modal shows the fallback command.
    pub fn note_provider_login_open_failed(&mut self) {
        self.provider_login.open_failed = true;
    }

    /// Scrolls the detail output pane inside `ActiveModal::ToolInspector`.
    pub fn tool_inspector_scroll_detail(&mut self, delta: isize) {
        if let ActiveModal::ToolInspector { detail_scroll, .. } = &mut self.active_modal {
            if delta < 0 {
                *detail_scroll = detail_scroll.saturating_sub(delta.unsigned_abs());
            } else {
                *detail_scroll = detail_scroll.saturating_add(delta as usize);
            }
        }
    }

    /// Requests the next retained output page for the currently selected tool call
    /// inside `ActiveModal::ToolInspector`.
    pub fn request_more_selected_tool_output(&mut self) -> Option<ClientCommand> {
        let ActiveModal::ToolInspector { selected, .. } = self.active_modal else {
            return None;
        };
        let session_id = self.session_id.clone()?;
        let mut idx = 0usize;
        for item in &mut self.items {
            if let TranscriptItem::ToolGroup(group) = item {
                for tool in &mut group.items {
                    if idx == selected {
                        if tool.has_more_output && !tool.loading_more {
                            tool.loading_more = true;
                            return Some(ClientCommand::GetToolCallOutput {
                                session_id,
                                call_id: tool.call_id.clone(),
                                offset_bytes: tool.output.len() as u64,
                                max_bytes: 0,
                            });
                        }
                        return None;
                    }
                    idx += 1;
                }
            }
        }
        None
    }

    fn all_tool_calls(&self) -> Vec<&ToolActivity> {
        let mut out = Vec::new();
        for item in &self.items {
            if let TranscriptItem::ToolGroup(group) = item {
                for tool in &group.items {
                    out.push(tool);
                }
            }
        }
        out
    }

    /// Opens the `Ctrl+R` Rewind overlay modal and asks for the checkpoint list.
    pub fn open_rewind_modal(&mut self) {
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        self.checkpoints = None;
        self.active_modal = ActiveModal::Rewind {
            selected: 0,
            confirm: false,
        };
        self.outbox
            .push(ClientCommand::ListCheckpoints { session_id });
    }

    /// `Enter` in the Rewind modal: the first press selects, the second confirms and
    /// returns the command.
    pub fn accept_rewind(&mut self) -> Option<ClientCommand> {
        let ActiveModal::Rewind { selected, confirm } = self.active_modal else {
            return None;
        };
        let checkpoint_id = self
            .checkpoints
            .as_ref()?
            .get(selected)?
            .checkpoint_id
            .clone();
        if !confirm {
            self.active_modal = ActiveModal::Rewind {
                selected,
                confirm: true,
            };
            return None;
        }
        self.close_modal();
        Some(ClientCommand::RestoreCheckpoint {
            session_id: self.session_id.clone()?,
            checkpoint_id,
        })
    }

    /// `Esc` in the Rewind modal: back to the list, or close it.
    pub fn back_from_rewind(&mut self) {
        match &mut self.active_modal {
            ActiveModal::Rewind { confirm, .. } if *confirm => *confirm = false,
            _ => self.close_modal(),
        }
    }

    /// Closes any active overlay modal.
    pub fn close_modal(&mut self) {
        if matches!(self.active_modal, ActiveModal::PermissionReview { .. }) {
            self.approval_fully_shown.set(false);
            self.approval_max_scroll.set(0);
        }
        self.settings.close();
        self.provider_login.cancel_sign_out_confirm();
        self.active_modal = ActiveModal::None;
    }

    /// Opens the `Ctrl+Q` Task Queue & Subagents drawer.
    pub fn open_queue_modal(&mut self) {
        self.active_modal = ActiveModal::Queue;
        self.outbox
            .push(ClientCommand::ListSubagents { session_id: None });
    }

    /// Opens the settings on `tab` and asks the daemon for what it shows.
    pub fn open_settings_modal(&mut self, tab: SettingsTab) {
        self.active_modal = ActiveModal::Settings;
        let context = settings_context(&self.session_id, &self.trust, &self.provider_health);
        self.outbox.extend(self.settings.open(tab, context));
    }

    /// Applies movement preset, TUI theme preset, and TUI shortcuts from settings
    /// currently in effect. Text with a problem changes nothing.
    fn apply_tui_personalization(&mut self, raw_toml: &SecretText, problem: Option<&str>) {
        if problem.is_none()
            && let Ok(config) = ZealConfig::parse(Path::new("config.toml"), raw_toml.expose())
        {
            self.preset = Preset::from_name(&config.keybindings.preset);
            self.theme = self
                .theme
                .with_preset(ThemePreset::from_name(&config.tui.theme));
            self.shortcuts = TuiShortcuts::from_config(&config.tui.shortcuts);
        }
    }

    pub(crate) fn show_theme_status(&mut self) {
        let current = self.theme.preset().as_str();
        let forced = if self.theme.mode().is_monochrome() {
            " (monochrome forced by NO_COLOR/TERM)"
        } else {
            ""
        };
        let available = TUI_THEMES.join(", ");
        self.show_notice(format!(
            "TUI theme: {current}{forced}. Available: {available}. Use /theme <preset> or /theme reset."
        ));
    }

    pub(crate) fn set_tui_theme(&mut self, name: &str) {
        let normalized = name.trim().to_ascii_lowercase();
        if !TUI_THEMES.contains(&normalized.as_str()) {
            self.show_notice(format!(
                "Unknown TUI theme '{name}'. Available: {}.",
                TUI_THEMES.join(", ")
            ));
            return;
        }
        let Some(raw) = self.settings_raw_toml.as_ref() else {
            self.show_notice("Settings are not loaded yet; try again in a moment.");
            return;
        };
        match set_tui_theme_toml(raw.expose(), &normalized) {
            Ok(updated) => {
                let preset = ThemePreset::from_name(&normalized);
                self.theme = self.theme.with_preset(preset);
                self.outbox.push(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: self.settings_sha256.clone(),
                });
                let note = if self.theme.mode().is_monochrome() {
                    " (saved; monochrome forced by NO_COLOR/TERM)"
                } else {
                    ""
                };
                self.show_notice(format!("TUI theme set to {normalized}{note}."));
            }
            Err(err) => self.show_notice(format!("Could not update TUI theme: {err}")),
        }
    }

    pub(crate) fn show_shortcuts_status(&mut self) {
        let mut parts = vec![format!("Movement preset: {}", self.preset_name())];
        let bindings = TuiShortcutAction::ALL
            .iter()
            .map(|action| {
                let mark = if self.shortcuts.is_customized(*action) {
                    "*"
                } else {
                    ""
                };
                format!("{}={}{mark}", action.name(), self.shortcuts.label(*action))
            })
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("TUI shortcuts: {bindings}"));
        if !self.shortcuts.problems().is_empty() {
            parts.push(format!("[WARN] {}", self.shortcuts.problems().join("; ")));
        }
        parts.push("Use /keys reset to restore default TUI shortcuts.".to_string());
        self.show_notice(parts.join("\n"));
    }

    pub(crate) fn reset_tui_shortcuts(&mut self) {
        let Some(raw) = self.settings_raw_toml.as_ref() else {
            self.show_notice("Settings are not loaded yet; try again in a moment.");
            return;
        };
        match reset_tui_shortcuts_toml(raw.expose()) {
            Ok(updated) => {
                self.shortcuts = TuiShortcuts::default();
                self.outbox.push(ClientCommand::UpdateSettings {
                    raw_toml: SecretText::new(updated),
                    expected_sha256: self.settings_sha256.clone(),
                });
                self.show_notice("Restored default TUI shortcuts.");
            }
            Err(err) => self.show_notice(format!("Could not reset TUI shortcuts: {err}")),
        }
    }

    /// Applies a movement key of the preset to the open list. `false` if it is not one, or
    /// if the key has another meaning now: no list is open, a permission question is shown,
    /// text is typed, or the list uses that letter itself.
    pub(crate) fn move_in_list(&mut self, key: KeyEvent) -> bool {
        /// As far as a page key goes in the lists and drawers.
        const PAGE_ROWS: usize = 10;
        /// More rows than any list has.
        const ALL_ROWS: usize = 10_000;

        let in_permission_review =
            matches!(self.active_modal, ActiveModal::PermissionReview { .. });
        if self.active_modal == ActiveModal::None
            || (!self.pending_approvals.is_empty() && !in_permission_review)
        {
            return false;
        }
        let Some(movement) = movement_for(self.preset, &key) else {
            return false;
        };
        let (code, rows) = match movement {
            Movement::Down => (KeyCode::Down, 1),
            Movement::Up => (KeyCode::Up, 1),
            Movement::PageDown => (KeyCode::PageDown, PAGE_ROWS),
            Movement::PageUp => (KeyCode::PageUp, PAGE_ROWS),
            Movement::First => (KeyCode::Up, ALL_ROWS),
            Movement::Last => (KeyCode::Down, ALL_ROWS),
        };
        let down = matches!(code, KeyCode::Down | KeyCode::PageDown);
        if self.active_modal == ActiveModal::Settings {
            if self.settings.takes_text() || self.settings.uses_key(key) {
                return false;
            }
            // Like the arrow and page keys, which also answer a question there with no.
            self.settings_key(KeyEvent::new(code, KeyModifiers::NONE));
            if rows == ALL_ROWS {
                self.settings.move_to_end(down);
            }
            return true;
        }
        for _ in 0..rows {
            if down {
                self.modal_move_down();
            } else {
                self.modal_move_up();
            }
        }
        true
    }

    /// Handles a key while the settings are open. They see every key first, so that no
    /// typed secret can end up in the composer or trigger a shortcut.
    pub(crate) fn settings_key(&mut self, key: KeyEvent) {
        let context = settings_context(&self.session_id, &self.trust, &self.provider_health);
        match self.settings.handle_key(key, context) {
            Some(commands) => self.outbox.extend(commands),
            None => self.close_modal(),
        }
    }

    /// Returns the `CancelTask` command for the selected task in the Queue drawer.
    #[must_use]
    pub fn queue_cancel_command(&self) -> Option<ClientCommand> {
        self.queue_drawer.cancel_selected_command()
    }

    /// Returns the session ID for the selected task in the Queue drawer.
    #[must_use]
    pub fn queue_selected_session_id(&self) -> Option<String> {
        self.queue_drawer.selected_session_id()
    }

    /// Returns the `RequestCrossReview` command for the worktree in Diff Review.
    #[must_use]
    pub fn diff_request_review_command(&self) -> Option<ClientCommand> {
        self.diff_review
            .request_review_command(self.session_id.as_deref()?)
    }

    /// Returns the `AddressReviewFindings` command for the active cross-agent review.
    #[must_use]
    pub fn diff_address_findings_command(&self) -> Option<ClientCommand> {
        self.diff_review
            .address_findings_command(self.session_id.as_deref()?)
    }

    /// Opens the `Ctrl+D` Diff Review modal.
    pub fn open_diff_review_modal(&mut self) {
        self.diff_review.reset();
        self.active_modal = ActiveModal::DiffReview;
    }

    /// Toggles accept/reject on the currently focused diff hunk.
    pub fn diff_toggle_current(&mut self) {
        self.diff_review.toggle_current();
    }

    /// Returns the `ApplyWorktreeHunks` command for selected hunks in Diff Review.
    #[must_use]
    pub fn diff_apply_command(&self) -> Option<ClientCommand> {
        self.diff_review.apply_command()
    }

    /// Returns the `RemoveWorktree` command for the worktree in Diff Review.
    #[must_use]
    pub fn diff_remove_command(&self) -> Option<ClientCommand> {
        self.diff_review.remove_command()
    }

    /// Moves modal selection upward by one row.
    pub fn modal_move_up(&mut self) {
        match &mut self.active_modal {
            ActiveModal::None => {}
            ActiveModal::Sessions { selected }
            | ActiveModal::ModelMode { selected }
            | ActiveModal::Handoff { selected } => {
                *selected = selected.saturating_sub(1);
            }
            ActiveModal::Trust { scroll }
            | ActiveModal::PermissionReview { scroll }
            | ActiveModal::Help { scroll } => {
                *scroll = scroll.saturating_sub(1);
            }
            ActiveModal::ToolInspector {
                selected,
                detail_scroll,
            } => {
                *selected = selected.saturating_sub(1);
                *detail_scroll = 0;
            }
            ActiveModal::Rewind { selected, confirm } => {
                *selected = selected.saturating_sub(1);
                *confirm = false;
            }
            ActiveModal::DiffReview => self.diff_review.move_up(),
            ActiveModal::Queue => self.queue_drawer.move_up(),
            ActiveModal::ConfirmRetry | ActiveModal::Settings | ActiveModal::ProviderLogin => {}
        }
    }

    /// Moves modal selection downward by one row, clamped to the active list length.
    pub fn modal_move_down(&mut self) {
        if let ActiveModal::ModelMode { selected } = self.active_modal {
            let max_idx = self.model_mode_choices().len().saturating_sub(1);
            self.active_modal = ActiveModal::ModelMode {
                selected: (selected + 1).min(max_idx),
            };
            return;
        }
        match &mut self.active_modal {
            ActiveModal::None | ActiveModal::ModelMode { .. } => {}
            ActiveModal::Sessions { selected } => {
                // Sessions list includes a trailing "+ New session" entry.
                let max_idx = self.sessions.len();
                *selected = (*selected + 1).min(max_idx);
            }
            ActiveModal::Handoff { selected } => {
                let max_idx = HANDOFF_OPTIONS.len().saturating_sub(1);
                *selected = (*selected + 1).min(max_idx);
            }
            ActiveModal::Trust { scroll } => {
                *scroll = (*scroll + 1).min(self.trust_max_scroll.get());
            }
            ActiveModal::PermissionReview { scroll } => {
                *scroll = (*scroll + 1).min(self.approval_max_scroll.get());
            }
            ActiveModal::Help { scroll } => {
                *scroll = (*scroll + 1).min(self.help_max_scroll.get());
            }
            ActiveModal::ToolInspector {
                selected,
                detail_scroll,
            } => {
                let count = self
                    .items
                    .iter()
                    .map(|it| match it {
                        TranscriptItem::ToolGroup(g) => g.items.len(),
                        _ => 0,
                    })
                    .sum::<usize>();
                *selected = (*selected + 1).min(count.saturating_sub(1));
                *detail_scroll = 0;
            }
            ActiveModal::Rewind { selected, confirm } => {
                let count = self.checkpoints.as_ref().map_or(0, Vec::len);
                *selected = (*selected + 1).min(count.saturating_sub(1));
                *confirm = false;
            }
            ActiveModal::DiffReview => self.diff_review.move_down(),
            ActiveModal::Queue => self.queue_drawer.move_down(),
            ActiveModal::ConfirmRetry | ActiveModal::Settings | ActiveModal::ProviderLogin => {}
        }
    }

    /// Jumps scrollable modals (`PermissionReview`, `Trust`, `Help`) to the top.
    pub fn modal_move_first(&mut self) {
        match &mut self.active_modal {
            ActiveModal::Trust { scroll }
            | ActiveModal::PermissionReview { scroll }
            | ActiveModal::Help { scroll } => *scroll = 0,
            _ => {}
        }
    }

    /// Jumps scrollable modals (`PermissionReview`, `Trust`, `Help`) to the bottom.
    pub fn modal_move_last(&mut self) {
        match &mut self.active_modal {
            ActiveModal::Trust { scroll } => *scroll = self.trust_max_scroll.get(),
            ActiveModal::PermissionReview { scroll } => *scroll = self.approval_max_scroll.get(),
            ActiveModal::Help { scroll } => *scroll = self.help_max_scroll.get(),
            _ => {}
        }
    }

    /// Toggles whether tool activity groups are expanded or collapsed.
    pub fn toggle_tool_tree(&mut self) {
        self.tool_tree_expanded = !self.tool_tree_expanded;
        for item in &mut self.items {
            if let TranscriptItem::ToolGroup(group) = item {
                group.expanded = self.tool_tree_expanded;
                group.user_toggled = true;
            }
        }
    }

    /// Applies an incoming [`EventEnvelope`] to the UI state.
    pub fn apply_event(&mut self, envelope: EventEnvelope) {
        let is_global = matches!(
            envelope.event,
            ServerEvent::SessionList { .. }
                | ServerEvent::SessionCreated { .. }
                | ServerEvent::CommandRejected { .. }
                | ServerEvent::ProviderHealthUpdated { .. }
                | ServerEvent::ProviderLoginUpdated { .. }
                | ServerEvent::ProviderLoginPrompt { .. }
                | ServerEvent::ProviderModelsUpdated { .. }
                | ServerEvent::TaskQueueUpdated { .. }
                | ServerEvent::SubagentUpdated { .. }
                | ServerEvent::SubagentList { .. }
                | ServerEvent::ConnectionsSnapshot { .. }
                | ServerEvent::ConnectionSetupChecked { .. }
                | ServerEvent::ConnectionUpdated { .. }
                | ServerEvent::ConnectionActionFailed { .. }
        );
        if !is_global
            && !envelope.session_id.is_empty()
            && self.session_id.as_deref() != Some(envelope.session_id.as_str())
        {
            return;
        }
        if matches!(envelope.event, ServerEvent::CommandRejected { .. })
            && !envelope.session_id.is_empty()
            && self.session_id.as_deref() != Some(envelope.session_id.as_str())
        {
            return;
        }

        let event_seq = envelope.seq;
        self.last_seq = self.last_seq.max(event_seq);
        self.queued_messages.apply(&envelope.event);
        match envelope.event {
            ServerEvent::SessionCreated { session_id, .. } => {
                if self.session_id.as_deref() == Some(session_id.as_str()) {
                    // First event of every history: what was shown so far is repeated.
                    self.clear_transcript();
                }
                self.session_id = Some(session_id);
                if !self.explicit_backend
                    && !self.session_backend_known
                    && let Some(default_backend) = self
                        .parsed_settings_config()
                        .and_then(|c| c.routing.default_backend)
                {
                    self.active_backend = default_backend;
                }
                self.maybe_run_startup_guidance();
            }
            ServerEvent::SessionUpdated {
                session_id,
                autonomy_mode,
                active_backend,
                model,
                acp_agent,
                account,
                reasoning_effort,
            } => {
                self.account = account;
                self.reasoning_effort = reasoning_effort;
                self.session_id = Some(session_id);
                self.autonomy_mode = autonomy_mode;
                self.active_backend = active_backend;
                self.model = model;
                self.acp_agent = acp_agent;
                self.session_backend_known = true;
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.items.push(TranscriptItem::System(format!(
                    "session updated: backend={} mode={autonomy_mode:?}",
                    active_backend.as_str()
                )));
                self.scroll_from_bottom.set(0);
            }
            ServerEvent::SessionActivityChanged { .. } => {}
            ServerEvent::SessionList { sessions } => {
                self.sessions = sessions;
                if let Some(sid) = self.session_id.as_deref()
                    && let Some(summary) =
                        self.sessions.iter().find(|s| s.session_id == sid).cloned()
                {
                    self.active_backend = summary.active_backend;
                    self.model = summary.model;
                    self.acp_agent = summary.acp_agent;
                    self.account = summary.account;
                    self.reasoning_effort = summary.reasoning_effort;
                    self.autonomy_mode = summary.autonomy_mode;
                    self.session_backend_known = true;
                }
                if let ActiveModal::Sessions { selected } = &mut self.active_modal {
                    *selected = (*selected).min(self.sessions.len());
                }
            }
            ServerEvent::ReplayComplete { .. } => {
                self.replaying = false;
                // The history is complete, so a prompt that it does not show never arrived.
                if self.pending_submission.is_some() {
                    self.restore_submission();
                    self.pending_submission = None;
                    self.push_system(
                        "Your last message was not sent. It is back in the prompt.".to_string(),
                    );
                }
                if let Some(line) = self.pending_update_line.take() {
                    self.push_system(line);
                }
                self.query_trust();
            }
            ServerEvent::UserMessage { content } => {
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.rate_limit_notice = None;
                self.recovery_sent = false;
                self.confirm_submission(event_seq, &content);
                // A message can arrive during a turn, which goes on.
                if self.agent_state == "idle" {
                    self.turn_error_items.clear();
                    self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
                }
                self.items.push(TranscriptItem::User {
                    content,
                    seq: event_seq,
                });
                self.jump_to_bottom();
            }
            ServerEvent::AgentStateChanged { state } => {
                if state == "idle" {
                    self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
                } else if state == "streaming" {
                    self.recovery_sent = false;
                    self.turn_error_items.clear();
                }
                self.agent_state = state;
            }
            ServerEvent::ThinkingDelta { text } => {
                if self.streaming_thinking
                    && let Some(TranscriptItem::Thinking(buf)) = self.items.last_mut()
                {
                    buf.push_str(&text);
                } else {
                    self.streaming_assistant = false;
                    self.streaming_thinking = true;
                    self.items.push(TranscriptItem::Thinking(text));
                }
            }
            ServerEvent::TokenDelta { text } => {
                self.streaming_thinking = false;
                if self.streaming_assistant
                    && let Some(TranscriptItem::Assistant(buf)) = self.items.last_mut()
                {
                    buf.push_str(&text);
                } else {
                    self.streaming_assistant = true;
                    self.items.push(TranscriptItem::Assistant(text));
                }
            }
            ServerEvent::ToolCallStarted {
                call_id,
                tool_name,
                input_summary,
                target,
                detail,
            } => {
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                let clean_name = zeal_protocol::sanitize_single_line_text(&tool_name);
                let clean_target = zeal_protocol::sanitize_single_line_text(
                    target.as_deref().unwrap_or(&input_summary),
                );
                let clean_detail = detail
                    .map(|d| zeal_protocol::sanitize_terminal_text(&d))
                    .filter(|d| !d.trim().is_empty());
                let activity = ToolActivity {
                    call_id,
                    kind: TuiToolKind::from_name(&clean_name),
                    tool_name: clean_name,
                    target: clean_target,
                    detail: clean_detail,
                    result_summary: None,
                    status: zeal_protocol::ToolCallStatus::Running,
                    duration_ms: None,
                    output: String::new(),
                    total_output_bytes: 0,
                    truncated_at_capture: false,
                    has_more_output: false,
                    loading_more: false,
                };
                if let Some(TranscriptItem::ToolGroup(group)) = self.items.last_mut() {
                    group.items.push(activity);
                } else {
                    self.items.push(TranscriptItem::ToolGroup(ToolGroupItem {
                        items: vec![activity],
                        expanded: self.tool_tree_expanded,
                        user_toggled: false,
                    }));
                }
            }
            ServerEvent::ToolCallOutput {
                call_id,
                chunk,
                is_error: _,
            } => {
                if let Some(tool) = self.find_tool_mut(&call_id) {
                    let clean = zeal_protocol::sanitize_terminal_text(&chunk);
                    append_bounded_tui(&mut tool.output, &clean, MAX_TUI_TOOL_OUTPUT_BYTES);
                    tool.total_output_bytes = tool.total_output_bytes.max(tool.output.len() as u64);
                }
            }
            ServerEvent::ToolCallCompleted {
                call_id,
                is_error,
                summary,
                status,
                duration_ms,
                output_preview,
                total_output_bytes,
                truncated,
                has_more_output,
            } => {
                if let Some(tool) = self.find_tool_mut(&call_id) {
                    tool.status = status.unwrap_or(if is_error || tool.is_error() {
                        zeal_protocol::ToolCallStatus::Failed
                    } else {
                        zeal_protocol::ToolCallStatus::Completed
                    });
                    if duration_ms.is_some() {
                        tool.duration_ms = duration_ms;
                    }
                    let clean_summary = zeal_protocol::sanitize_single_line_text(&summary);
                    if !clean_summary.is_empty() {
                        tool.result_summary = Some(clean_summary);
                    }
                    if tool.output.is_empty()
                        && let Some(preview) = output_preview
                    {
                        let clean_preview = zeal_protocol::sanitize_terminal_text(&preview);
                        append_bounded_tui(
                            &mut tool.output,
                            &clean_preview,
                            MAX_TUI_TOOL_OUTPUT_BYTES,
                        );
                    }
                    if let Some(total) = total_output_bytes {
                        tool.total_output_bytes = total.max(tool.output.len() as u64);
                    } else {
                        tool.total_output_bytes =
                            tool.total_output_bytes.max(tool.output.len() as u64);
                    }
                    tool.has_more_output = has_more_output;
                    tool.truncated_at_capture = truncated && !has_more_output;
                }
            }
            ServerEvent::ToolCallOutputPage {
                session_id,
                call_id,
                content,
                offset_bytes,
                total_bytes,
                truncated_at_capture,
                has_more,
                ..
            } => {
                if self.session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                if let Some(tool) = self.find_tool_mut(&call_id) {
                    tool.loading_more = false;
                    let clean = zeal_protocol::sanitize_terminal_text(&content);
                    if offset_bytes as usize == tool.output.len()
                        || (offset_bytes == 0 && tool.output.is_empty())
                    {
                        append_bounded_tui(&mut tool.output, &clean, MAX_TUI_TOOL_OUTPUT_BYTES);
                    }
                    tool.total_output_bytes = total_bytes.max(tool.output.len() as u64);
                    tool.truncated_at_capture = truncated_at_capture;
                    tool.has_more_output = has_more;
                }
            }
            ServerEvent::PermissionRequested {
                request_id,
                tool_name,
                summary,
                detail,
                details,
                ..
            } => {
                // The approval card hides the sign-out question, so withdraw it.
                if self.is_confirming_provider_logout() {
                    self.provider_login.cancel_sign_out_confirm();
                    if self.active_modal == ActiveModal::ProviderLogin {
                        self.active_modal = ActiveModal::None;
                    }
                }
                if let Some(idx) = self
                    .pending_approvals
                    .iter()
                    .position(|p| p.request_id == request_id)
                {
                    let existing = &mut self.pending_approvals[idx];
                    let changed = existing.tool_name != tool_name
                        || existing.summary != summary
                        || existing.detail != detail
                        || existing.details != details;
                    existing.tool_name = tool_name;
                    existing.summary = summary;
                    existing.detail = detail;
                    existing.details = details;
                    if idx == self.selected_approval && changed {
                        self.reset_approval_review();
                    }
                } else {
                    let was_empty = self.pending_approvals.is_empty();
                    self.pending_approvals.push(PendingApproval {
                        request_id,
                        tool_name,
                        summary,
                        detail,
                        details,
                    });
                    if was_empty {
                        self.selected_approval = 0;
                        self.reset_approval_review();
                    }
                }
            }
            ServerEvent::PermissionResolved { request_id, .. } => {
                if let Some(pos) = self
                    .pending_approvals
                    .iter()
                    .position(|p| p.request_id == request_id)
                {
                    self.pending_approvals.remove(pos);
                    if pos < self.selected_approval {
                        self.selected_approval -= 1;
                    } else if pos == self.selected_approval {
                        self.selected_approval = self
                            .selected_approval
                            .min(self.pending_approvals.len().saturating_sub(1));
                        self.reset_approval_review();
                    }
                    if self.pending_approvals.is_empty()
                        && matches!(self.active_modal, ActiveModal::PermissionReview { .. })
                    {
                        self.active_modal = ActiveModal::None;
                    }
                }
            }
            ServerEvent::UsageUpdated {
                input_tokens,
                output_tokens,
                ..
            } => {
                if let Some(inp) = input_tokens {
                    self.input_tokens = self.input_tokens.saturating_add(inp);
                }
                if let Some(out) = output_tokens {
                    self.output_tokens = self.output_tokens.saturating_add(out);
                }
            }
            ServerEvent::ModelReported { report } => {
                self.model_report = Some(report);
            }
            ServerEvent::RateLimitHit {
                backend,
                reset_at_unix,
                message,
            } => {
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.rate_limit_notice = Some(format!("LIMIT:{}", backend.as_str()));
                let reset_suffix = reset_at_unix
                    .map(|ts| format!(" ({})", reset_text(ts, unix_now())))
                    .unwrap_or_default();
                self.turn_error_items.push(self.items.len());
                self.items.push(TranscriptItem::System(format!(
                    "rate limit ({}): {message}{reset_suffix}",
                    backend.as_str()
                )));
            }
            ServerEvent::PlanUpdated { entries, .. } => {
                self.plan_entries = entries;
            }
            ServerEvent::TurnCompleted => {
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.rate_limit_notice = None;
                self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
            }
            ServerEvent::TurnCancelled => {
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.rate_limit_notice = None;
                self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
                // The summary before this event already names the outcome.
                if !matches!(self.items.last(), Some(TranscriptItem::TurnSummary(_))) {
                    self.items
                        .push(TranscriptItem::System("turn cancelled".to_string()));
                }
            }
            ServerEvent::TurnSummary { summary } => {
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.rate_limit_notice = None;
                let orphan_status = if summary.outcome == zeal_protocol::TurnOutcome::Failed {
                    zeal_protocol::ToolCallStatus::Failed
                } else {
                    zeal_protocol::ToolCallStatus::Cancelled
                };
                self.finalize_orphan_running_tools(orphan_status);
                self.items.push(TranscriptItem::TurnSummary(summary));
            }
            ServerEvent::Error { message } => {
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Failed);
                self.turn_error_items.push(self.items.len());
                self.items
                    .push(TranscriptItem::System(format!("error: {message}")));
            }
            ServerEvent::TurnQueued { .. } => {}
            ServerEvent::TurnInterrupted {
                turn_seq,
                kind,
                reason,
                hint,
                reset_at_unix,
                has_partial_output,
                had_side_effects,
                ambiguous_tools,
                affected_tools,
            } => {
                self.recovery_sent = false;
                // This block says the same as the lines before it.
                for idx in std::mem::take(&mut self.turn_error_items).into_iter().rev() {
                    if matches!(self.items.get(idx), Some(TranscriptItem::System(_))) {
                        self.items.remove(idx);
                    }
                }
                self.items
                    .push(TranscriptItem::Recovery(Box::new(FailedTurn {
                        turn_seq,
                        kind,
                        reason,
                        hint,
                        reset_at_unix,
                        has_partial_output,
                        had_side_effects,
                        ambiguous_tools,
                        affected_tools,
                    })));
            }
            ServerEvent::CommandRejected { reason } => {
                self.clear_tool_loading_flags();
                if matches!(self.active_modal, ActiveModal::Settings) {
                    // The modal sent it. The transcript and a running answer stay as they are.
                    self.settings.set_rejected(&reason);
                    return;
                }
                self.streaming_assistant = false;
                self.streaming_thinking = false;
                self.recovery_sent = false;
                self.restore_submission();
                self.items.push(TranscriptItem::System(format!(
                    "command rejected: {reason}"
                )));
            }
            ServerEvent::WorkspaceTrustStatus {
                workspace_root,
                state,
                bundle_sha256,
                files,
                notices,
            } => {
                // Replies carry no session; the event of a restricted turn does.
                if envelope.session_id.is_empty() {
                    self.apply_trust_status(TrustReview {
                        workspace_root,
                        state,
                        bundle_sha256,
                        files,
                        notices,
                    });
                } else if state.is_restricted() {
                    self.push_system(format!(
                        "project configuration is not trusted ({state:?}); running read-only"
                    ));
                    if !self.replaying {
                        self.query_trust();
                    }
                }
            }
            ServerEvent::CheckpointCreated { .. } => {}
            ServerEvent::CheckpointList {
                session_id,
                checkpoints,
            } => {
                if self.session_id.as_deref() == Some(session_id.as_str()) {
                    self.checkpoints = Some(checkpoints);
                }
            }
            ServerEvent::CheckpointFailed { reason, .. } => {
                self.push_system(format!("no checkpoint taken: {reason}"));
            }
            ServerEvent::CheckpointRestored {
                restored_files,
                deleted_files,
                skipped,
                ..
            } => {
                let mut text = format!(
                    "rewound: {restored_files} file(s) restored, {deleted_files} file(s) removed"
                );
                if !skipped.is_empty() {
                    text.push_str(&format!("\nleft untouched: {}", skipped.join(", ")));
                }
                self.push_system(text);
                // No turn runs during a rewind, and the event that ended the last
                // one may be gone.
                self.agent_state = "idle".to_string();
                if !self.replaying
                    && let Some(session_id) = self.session_id.clone()
                {
                    // Part of the conversation no longer exists; load what is left.
                    self.replaying = true;
                    self.outbox
                        .push(ClientCommand::ResyncSession { session_id });
                }
            }
            ServerEvent::HookCompleted {
                stage,
                hook,
                ok,
                detail,
            } => {
                let verdict = if ok { "passed" } else { "failed" };
                let mut text = format!("{} hook '{hook}' {verdict}", stage.as_str());
                if !ok && !detail.is_empty() {
                    text.push('\n');
                    text.push_str(&detail);
                }
                self.push_system(text);
            }
            ServerEvent::VerificationFailed {
                hook,
                attempt,
                max_attempts,
                ..
            } => {
                let next = if attempt < max_attempts {
                    "; sent back to the agent"
                } else {
                    ""
                };
                self.push_system(format!(
                    "verification '{hook}' failed (attempt {attempt}/{max_attempts}){next}"
                ));
            }
            ServerEvent::WorktreeList { worktrees } => {
                if let Some(active) = worktrees
                    .into_iter()
                    .find(|w| w.status == zeal_protocol::WorktreeStatus::Active)
                {
                    self.outbox.push(ClientCommand::GetWorktreeDiff {
                        worktree_id: active.id,
                    });
                } else {
                    self.diff_review.loaded = true;
                }
            }
            ServerEvent::DiffUpdated { worktree_id, files } => {
                self.diff_review.set_diff(worktree_id, files);
            }
            ServerEvent::WorktreeStatusChanged { worktree } => {
                self.push_system(format!(
                    "worktree {} status: {:?}",
                    worktree.id, worktree.status
                ));
            }
            ServerEvent::WorktreeMerged {
                worktree_id,
                applied_files,
                applied_hunks,
                ..
            } => {
                self.push_system(format!(
                    "merged {applied_hunks} hunk(s) from {worktree_id} ({})",
                    applied_files.join(", ")
                ));
            }
            ServerEvent::HandoffCreated {
                from_backend,
                to_backend,
                reason,
                ..
            } => {
                self.active_backend = to_backend;
                self.session_backend_known = true;
                self.push_system(format!(
                    "── Handoff: {} -> {} ({}) ──",
                    from_backend.as_str(),
                    to_backend.as_str(),
                    escape_untrusted(&reason)
                ));
            }
            ServerEvent::ProviderHealthUpdated { providers } => {
                self.provider_health = providers;
            }
            ServerEvent::ProviderModelsUpdated { providers } => {
                self.set_provider_models(providers);
            }
            ServerEvent::ProviderLoginUpdated { status } => {
                self.provider_login.apply_status(status, &mut self.outbox);
            }
            ServerEvent::ProviderLoginPrompt {
                login_id,
                url,
                user_code,
            } => {
                self.provider_login.apply_prompt(&login_id, url, user_code);
            }
            ServerEvent::ContextCompacted {
                tokens_before,
                tokens_after,
                ..
            } => {
                self.push_system(format!(
                    "context compacted: about {} -> {} tokens",
                    format_approx_tokens(tokens_before),
                    format_approx_tokens(tokens_after)
                ));
            }
            ServerEvent::ContextCompactionFailed { reason } => {
                self.push_system(format!("context not compacted: {reason}"));
            }
            ServerEvent::ContextTainted { .. } => {}
            ServerEvent::PinnedContext { session_id, pins } => {
                if self.session_id.as_deref() == Some(session_id.as_str()) {
                    self.push_system(format_pins(&pins));
                }
            }
            ServerEvent::MemoryList { memories } => {
                self.push_system(format_memory_list(&memories));
            }
            ServerEvent::MemoryChanged { change, memory } => {
                self.push_system(format_memory_changed(change, &memory));
            }
            ServerEvent::UsageReport { days, rows } => {
                self.push_system(format_usage_report(days, &rows));
            }
            ServerEvent::ContextAttached { items } => {
                if let Some(line) = format_context_attached(&items) {
                    self.push_system(line);
                }
            }
            ServerEvent::ExtensionNotice { source, message } => {
                let clean_source = escape_untrusted(&source);
                let clean_msg = escape_untrusted(&message);
                let text = if clean_source.is_empty() {
                    clean_msg
                } else {
                    format!("{clean_source}: {clean_msg}")
                };
                self.push_system(text);
            }
            ServerEvent::SideChatQuestion {
                content,
                fresh,
                thread_id,
                target,
                ..
            } => {
                if thread_id.is_none() {
                    let route = target.and_then(|t| t.model);
                    self.side_chat.push_question(
                        envelope.seq,
                        content,
                        fresh,
                        self.replaying,
                        route,
                    );
                }
            }
            ServerEvent::SideChatAnswer {
                question_seq,
                content,
                error,
            } => {
                self.side_chat.apply_answer(question_seq, content, error);
            }
            ServerEvent::SideChatPromoted { question_seq } => {
                self.side_chat.mark_promoted(question_seq);
            }
            ServerEvent::ExtensionList {
                servers,
                plugins,
                skills,
            } => {
                if self.settings.drop_stale_list() {
                    return;
                }
                let section = self.pending_extension_section.take();
                if section.is_none() && self.settings.take_skills(&skills) {
                    return;
                }
                self.push_system(format_extension_list(section, &servers, &plugins, &skills));
            }
            ServerEvent::ConnectionsSnapshot { .. }
            | ServerEvent::ConnectionSetupChecked { .. }
            | ServerEvent::ConnectionUpdated { .. }
            | ServerEvent::ConnectionActionFailed { .. } => {}
            ServerEvent::SubagentUpdated { agent } => {
                self.queue_drawer.upsert_subagent(agent);
            }
            ServerEvent::SubagentList { agents, .. } => {
                for agent in agents {
                    self.queue_drawer.upsert_subagent(agent);
                }
            }
            ServerEvent::TaskQueueUpdated { tasks } => {
                self.queue_drawer.set_tasks(tasks);
            }
            ServerEvent::CrossReviewCompleted { review } => {
                if self.session_id.is_some()
                    && self.session_id.as_deref() != Some(review.session_id.as_str())
                {
                    return;
                }
                let count = review.findings.len();
                let reviewer = review.reviewer_backend.as_str();
                self.push_system(format!(
                    "cross-agent review {} ({reviewer}) completed: {count} finding(s)",
                    review.id
                ));
                self.diff_review.set_review(review);
            }
            ServerEvent::SettingsSnapshot {
                raw_toml,
                sha256,
                provider_keys,
                available_backends,
                restart_required,
                problem,
                sandbox_support,
                ..
            } => {
                self.apply_settings_state(
                    &raw_toml,
                    &sha256,
                    &provider_keys,
                    &available_backends,
                    problem.as_deref(),
                );
                self.settings.set_config(
                    raw_toml,
                    sha256,
                    provider_keys,
                    available_backends,
                    restart_required,
                    problem,
                    sandbox_support,
                    false,
                );
            }
            ServerEvent::SettingsReloaded {
                raw_toml,
                sha256,
                provider_keys,
                available_backends,
                restart_required,
                problem,
                sandbox_support,
                ..
            } => {
                self.apply_settings_state(
                    &raw_toml,
                    &sha256,
                    &provider_keys,
                    &available_backends,
                    problem.as_deref(),
                );
                self.settings.set_config(
                    raw_toml,
                    sha256,
                    provider_keys,
                    available_backends,
                    restart_required,
                    problem,
                    sandbox_support,
                    true,
                );
            }
            ServerEvent::UpdateStatus {
                latest_version,
                message,
                ..
            } => {
                if latest_version.is_some() && self.announced_update != latest_version {
                    self.announced_update = latest_version;
                    let line = escape_untrusted(&message);
                    // A replay would push the line out of sight, or clear it.
                    if self.replaying {
                        self.pending_update_line = Some(line);
                    } else {
                        self.push_system(line);
                    }
                }
                self.settings.set_update_result(message);
            }
            ServerEvent::ProfileStatsReport { stats } => self.settings.set_stats(stats),
            ServerEvent::DiskUsageReportEvent { report } => self.settings.set_storage(report),
            ServerEvent::GitPreferences {
                worktrees,
                origin,
                repos,
                ..
            } => self.settings.set_git_preferences(worktrees, origin, repos),
            ServerEvent::RepoPullDiscoveryUpdated { repos } => {
                self.settings.set_repo_pull_discovery(repos);
            }
            ServerEvent::OrphanWorktreesCleaned { removed, kept } => {
                self.settings.set_cleaned(removed, kept);
            }
            ServerEvent::SessionSearchResults { .. }
            | ServerEvent::MentionSuggestions { .. }
            | ServerEvent::WorkspaceInfo { .. }
            | ServerEvent::WorkspaceFileList { .. }
            | ServerEvent::WorkspaceFileContent { .. }
            | ServerEvent::TerminalStarted { .. }
            | ServerEvent::TerminalOutput { .. }
            | ServerEvent::TerminalExited { .. }
            | ServerEvent::SkillSaved { .. }
            | ServerEvent::SkillContent { .. }
            | ServerEvent::AuditLogReport { .. }
            | ServerEvent::BrowserStatus { .. }
            | ServerEvent::BrowserFrame { .. }
            | ServerEvent::BrowserConsoleEvent { .. }
            | ServerEvent::BrowserInfo { .. }
            | ServerEvent::TerminalInfo { .. }
            | ServerEvent::BrowserHistory { .. }
            | ServerEvent::SessionChanges { .. }
            | ServerEvent::BranchChanges { .. }
            | ServerEvent::CheckoutBranches { .. }
            | ServerEvent::CheckoutSwitched { .. }
            | ServerEvent::SessionPulls { .. }
            | ServerEvent::SessionPullsUpdated { .. }
            | ServerEvent::GitHubAccounts { .. }
            | ServerEvent::PullTab { .. }
            | ServerEvent::PullReviewDetails { .. }
            | ServerEvent::PullJobLogExcerpt { .. }
            | ServerEvent::ReviewFeedbackPreview { .. }
            | ServerEvent::ReviewFeedbackSent { .. }
            | ServerEvent::PullDraftBuilt { .. }
            | ServerEvent::PullMutationPrepared { .. }
            | ServerEvent::PullMutationCancelled { .. }
            | ServerEvent::PullMutationResult { .. } => {}
            ServerEvent::DaemonStopping { reason } => self.daemon_stopping = Some(reason),
        }
    }

    /// Appends a system line and ends any streaming assistant or thinking block.
    fn push_system(&mut self, text: String) {
        self.streaming_assistant = false;
        self.streaming_thinking = false;
        self.items.push(TranscriptItem::System(text));
    }

    fn finalize_orphan_running_tools(&mut self, fallback: zeal_protocol::ToolCallStatus) {
        for item in &mut self.items {
            if let TranscriptItem::ToolGroup(group) = item {
                for tool in &mut group.items {
                    if tool.status == zeal_protocol::ToolCallStatus::Running {
                        tool.status = fallback;
                    }
                }
            }
        }
    }

    fn clear_tool_loading_flags(&mut self) {
        for item in &mut self.items {
            if let TranscriptItem::ToolGroup(group) = item {
                for tool in &mut group.items {
                    tool.loading_more = false;
                }
            }
        }
    }

    fn find_tool_mut(&mut self, call_id: &str) -> Option<&mut ToolActivity> {
        for item in self.items.iter_mut().rev() {
            if let TranscriptItem::ToolGroup(group) = item
                && let Some(found) = group.items.iter_mut().find(|t| t.call_id == call_id)
            {
                return Some(found);
            }
        }
        None
    }

    /// Inserts a character at the active composer cursor position.
    pub fn handle_input_char(&mut self, c: char) {
        match c {
            '\n' | '\r' => self.insert_newline(),
            '\t' => {
                self.input.insert_str(self.input_cursor, "  ");
                self.input_cursor += 2;
            }
            c if c.is_control() => {}
            c => {
                self.input.insert(self.input_cursor, c);
                self.input_cursor += c.len_utf8();
            }
        }
    }

    /// Inserts a newline at the active composer cursor position.
    pub fn insert_newline(&mut self) {
        self.input.insert(self.input_cursor, '\n');
        self.input_cursor += 1;
    }

    /// Normalizes and inserts pasted text at the active cursor without submitting.
    pub fn handle_paste(&mut self, text: &str) {
        let cleaned = composer::sanitize_paste(text);
        if cleaned.is_empty() {
            return;
        }
        self.input.insert_str(self.input_cursor, &cleaned);
        self.input_cursor += cleaned.len();
    }

    /// Removes the grapheme cluster immediately before the cursor.
    pub fn handle_backspace(&mut self) {
        if self.input_cursor == 0 {
            return;
        }
        let prev = composer::prev_grapheme_boundary(&self.input, self.input_cursor);
        self.input.drain(prev..self.input_cursor);
        self.input_cursor = prev;
    }

    /// Removes the grapheme cluster immediately after the cursor.
    pub fn handle_delete(&mut self) {
        if self.input_cursor >= self.input.len() {
            return;
        }
        let next = composer::next_grapheme_boundary(&self.input, self.input_cursor);
        self.input.drain(self.input_cursor..next);
    }

    /// Moves the composer cursor left by one grapheme cluster.
    pub fn move_cursor_left(&mut self) {
        self.input_cursor = composer::prev_grapheme_boundary(&self.input, self.input_cursor);
    }

    /// Moves the composer cursor right by one grapheme cluster.
    pub fn move_cursor_right(&mut self) {
        self.input_cursor = composer::next_grapheme_boundary(&self.input, self.input_cursor);
    }

    /// Moves the composer cursor to the start of the current logical line.
    pub fn move_cursor_home(&mut self) {
        self.input_cursor = composer::line_start(&self.input, self.input_cursor);
    }

    /// Moves the composer cursor to the end of the current logical line.
    pub fn move_cursor_end(&mut self) {
        self.input_cursor = composer::line_end(&self.input, self.input_cursor);
    }

    /// Takes and clears the current prompt input buffer, resetting cursor and scroll.
    pub fn take_input(&mut self) -> String {
        self.input_cursor = 0;
        self.composer_scroll.set(0);
        std::mem::take(&mut self.input)
    }

    /// Scrolls the transcript upward by one line.
    pub fn scroll_up(&mut self) {
        self.scroll_up_by(1);
    }

    /// Scrolls the transcript downward by one line toward the latest message.
    pub fn scroll_down(&mut self) {
        self.scroll_down_by(1);
    }

    /// Scrolls the transcript upward by `lines` wrapped display lines.
    pub fn scroll_up_by(&mut self, lines: u16) {
        if lines > 0 {
            self.transcript_follow_bottom.set(false);
        }
        let cur = self.scroll_from_bottom.get();
        self.scroll_from_bottom.set(cur.saturating_add(lines));
    }

    /// Scrolls the transcript downward by `lines` wrapped display lines.
    pub fn scroll_down_by(&mut self, lines: u16) {
        let cur = self.scroll_from_bottom.get();
        let next = cur.saturating_sub(lines);
        self.scroll_from_bottom.set(next);
        if next == 0 {
            self.transcript_follow_bottom.set(true);
        }
    }

    /// Jumps the transcript back to the latest line and re-enables auto-follow.
    pub fn jump_to_bottom(&mut self) {
        self.scroll_from_bottom.set(0);
        self.transcript_follow_bottom.set(true);
    }

    fn status_backend_label(&self) -> String {
        let label = self.status_model_label();
        match self.account_label() {
            Some(account) => format!("{label} @ {account}"),
            None => label,
        }
    }

    fn status_model_label(&self) -> String {
        if self.active_backend == BackendKind::Acp {
            return match self
                .acp_agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(agent) => format!("acp/{}", escape_untrusted(agent)),
                None => "acp".to_string(),
            };
        }
        let explicit = zeal_protocol::explicit_model(self.model.as_deref());
        let config_default = if explicit.is_none()
            && self.active_backend == BackendKind::Native
            && self.settings_loaded
        {
            self.parsed_settings_config().and_then(|cfg| {
                zeal_protocol::explicit_model(Some(&cfg.llm.default_model)).map(ToString::to_string)
            })
        } else {
            None
        };
        let selection = explicit.or(config_default.as_deref());
        let backend = self.active_backend.as_str();
        match zeal_protocol::identify_model(
            self.active_backend,
            selection,
            self.model_report.as_ref(),
        ) {
            zeal_protocol::ModelIdentity::Default => format!("{backend}/default"),
            zeal_protocol::ModelIdentity::DefaultConfirmed { model } => {
                format!("{backend}/{} (default)", escape_untrusted(model))
            }
            zeal_protocol::ModelIdentity::Requested { model }
            | zeal_protocol::ModelIdentity::Confirmed { model } => {
                if explicit.is_none() && config_default.is_some() {
                    format!("{backend}/{} (default)", escape_untrusted(model))
                } else {
                    format!("{backend}/{}", escape_untrusted(model))
                }
            }
            zeal_protocol::ModelIdentity::AnsweredBy { requested, model } => {
                format!(
                    "{backend}/{} → {}",
                    escape_untrusted(requested),
                    escape_untrusted(model)
                )
            }
        }
    }

    /// Renders the Option A single-column TUI layout into `frame`.
    pub fn render(&self, frame: &mut Frame) {
        let area = frame.area();
        let size = (area.width, area.height);
        if self.approval_last_area.get() != Some(size) {
            self.approval_last_area.set(Some(size));
            self.approval_fully_shown.set(false);
        }
        if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
            self.render_small_terminal_fallback(frame, area);
            return;
        }

        let footer_height: u16 = 1;
        let composer_inner_width = usize::from(area.width.saturating_sub(2));
        let composer_layout =
            composer::layout_composer(&self.input, self.input_cursor, composer_inner_width);
        let desired_lines = composer_layout.rows.len().clamp(1, 4);
        let desired_composer_height = u16::try_from(desired_lines.saturating_add(2))
            .unwrap_or(6)
            .clamp(3, 6);
        let max_composer_height = area
            .height
            .saturating_sub(footer_height.saturating_add(1))
            .clamp(1, 6);
        let composer_height = desired_composer_height.min(max_composer_height);
        let inline_approval_lines = self.pending_approval().map(|pending| {
            let inner_width = usize::from(area.width.saturating_sub(2));
            approval_view::approval_lines(pending, inner_width, self.theme)
        });
        let approval_height = match (self.pending_approval(), &inline_approval_lines) {
            (Some(pending), Some(lines)) => {
                let desired = u16::try_from(lines.len().saturating_add(3)).unwrap_or(u16::MAX);
                let max_with_transcript = area.height.saturating_sub(
                    composer_height
                        .saturating_add(footer_height)
                        .saturating_add(4),
                );
                let max_without_transcript = area.height.saturating_sub(
                    composer_height
                        .saturating_add(footer_height)
                        .saturating_add(1),
                );
                let cap = if pending.is_memory_save() {
                    max_with_transcript.max(3)
                } else {
                    max_with_transcript.clamp(5, 12)
                };
                desired.min(cap).min(max_without_transcript)
            }
            _ => 0,
        };
        let transcript_min = if !self.pending_approvals.is_empty()
            && area.height
                < composer_height
                    .saturating_add(approval_height)
                    .saturating_add(footer_height)
                    .saturating_add(4)
        {
            0
        } else {
            3
        };

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(transcript_min),
                Constraint::Length(approval_height),
                Constraint::Length(composer_height),
                Constraint::Length(footer_height),
            ])
            .split(area);

        // 1. Top status bar (1 line)
        let session_label = self.session_id.as_deref().unwrap_or("<creating>");
        let backend_label = self.status_backend_label();
        let limit_suffix = self
            .rate_limit_notice
            .as_deref()
            .map(|n| format!(" | {n}"))
            .unwrap_or_default();
        let cooldown_badges = format_cooldown_badges(&self.provider_health);
        let cooldown_suffix = if cooldown_badges.is_empty() {
            String::new()
        } else {
            format!(" | {cooldown_badges}")
        };
        let trust_suffix = if self.trust.as_ref().is_some_and(|t| t.state.is_restricted()) {
            format!(
                " | [WARN] READ-ONLY: untrusted config ({})",
                self.shortcuts.label(TuiShortcutAction::Trust)
            )
        } else {
            String::new()
        };
        let plan_suffix = if self.plan_entries.is_empty() {
            String::new()
        } else {
            let done = self
                .plan_entries
                .iter()
                .filter(|e| e.status == zeal_protocol::PlanEntryStatus::Completed)
                .count();
            let total = self.plan_entries.len();
            let active = self
                .plan_entries
                .iter()
                .find(|e| e.status == zeal_protocol::PlanEntryStatus::InProgress)
                .map(|e| {
                    let s = e.active_form.as_deref().unwrap_or(e.content.as_str());
                    format!(" · {}", escape_untrusted(s))
                })
                .unwrap_or_default();
            format!(" | Plan: {done}/{total}{active}")
        };
        let full_status = format!(
            "Zeal | {} | {} | {:?} | {} | {} | tok:{}/{}{plan_suffix}{limit_suffix}{cooldown_suffix}{trust_suffix}",
            self.mode.as_str(),
            backend_label,
            self.autonomy_mode,
            session_label,
            self.agent_state,
            self.input_tokens,
            self.output_tokens,
        );
        let status_text = if full_status.chars().count() > usize::from(area.width)
            && !trust_suffix.is_empty()
        {
            format!(
                "Zeal | {} | {:?} | {} | {}{plan_suffix}{limit_suffix}{cooldown_suffix}{trust_suffix}",
                backend_label, self.autonomy_mode, session_label, self.agent_state,
            )
        } else {
            full_status
        };
        let status_text = match &self.disconnected {
            Some(_) if self.reconnecting => "[DISCONNECTED] Reconnecting…".to_string(),
            Some(reason) => format!("[DISCONNECTED] {}", escape_untrusted(reason)),
            None => status_text,
        };
        let status_bar = Paragraph::new(status_text).style(self.theme.status_bar());
        frame.render_widget(status_bar, chunks[0]);

        // 2. Center scrollable transcript panel (+ optional Side Chat panel)
        let (transcript_area, side_area) = if self.side_chat.is_open() {
            if frame.area().height < 24 || chunks[1].height < 6 {
                (None, Some(chunks[1]))
            } else {
                let side_height = (chunks[1].height * 2 / 5)
                    .max(3)
                    .min(chunks[1].height.saturating_sub(3));
                let split = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(3), Constraint::Length(side_height)])
                    .split(chunks[1]);
                (Some(split[0]), Some(split[1]))
            }
        } else {
            (Some(chunks[1]), None)
        };

        if let Some(area) = transcript_area {
            let lines = self.build_transcript_lines();
            let inner_height = area.height.saturating_sub(2);
            let inner_width = area.width.saturating_sub(2);

            let wrapped_total = wrapped_line_count(&lines, inner_width);
            let prev_total = self.last_wrapped_total.replace(wrapped_total);
            if !self.transcript_follow_bottom.get() && wrapped_total > prev_total && prev_total > 0
            {
                let delta = wrapped_total.saturating_sub(prev_total);
                self.scroll_from_bottom
                    .set(self.scroll_from_bottom.get().saturating_add(delta));
            }

            let max_scroll = wrapped_total.saturating_sub(inner_height);
            let clamped_from_bottom = self.scroll_from_bottom.get().min(max_scroll);
            self.scroll_from_bottom.set(clamped_from_bottom);
            if clamped_from_bottom == 0 {
                self.transcript_follow_bottom.set(true);
            }
            let effective_scroll = max_scroll.saturating_sub(clamped_from_bottom);
            let title = if self.transcript_follow_bottom.get() {
                "Transcript"
            } else {
                "Transcript [scrolled · End for latest]"
            };
            let transcript = Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).title(title))
                .wrap(Wrap { trim: false });

            frame.render_widget(transcript.scroll((effective_scroll, 0)), area);
        }

        if let Some(area) = side_area {
            self.side_chat.render_with_theme(frame, area, self.theme);
        }

        // 3. Conditional inline permission approval card
        if let (Some(pending), Some(all_lines)) = (self.pending_approval(), inline_approval_lines) {
            let approval_count = self.pending_approvals.len();
            let inner_width = usize::from(chunks[2].width.saturating_sub(2));
            let inner_height = usize::from(chunks[2].height.saturating_sub(2));
            let content_rows = inner_height.saturating_sub(1);
            let fits_inline = approval_view::all_lines_fit_width(&all_lines, inner_width)
                && content_rows >= all_lines.len();
            if !matches!(self.active_modal, ActiveModal::PermissionReview { .. }) {
                self.approval_fully_shown.set(fits_inline);
            }

            let mut card_lines = Vec::new();
            if inner_height == 0 {
                // Too short for any inner row; approval_fully_shown remains false.
            } else if fits_inline {
                card_lines.extend(all_lines);
                let base = if pending.allows_session() {
                    if inner_width >= 76 && (approval_count <= 1 || inner_width >= 88) {
                        "[Ctrl+Y] Allow once  [Ctrl+A] Allow session  [Ctrl+X] Deny  [Ctrl+E] Inspect"
                    } else if inner_width >= 60 {
                        "[Ctrl+Y] Once  [Ctrl+A] Session  [Ctrl+X] Deny  [Ctrl+E] View"
                    } else {
                        "^Y:Once ^A:Session ^X:Deny ^E:View"
                    }
                } else if inner_width >= 52 && (approval_count <= 1 || inner_width >= 64) {
                    "[Ctrl+Y] Allow once  [Ctrl+X] Deny  [Ctrl+E] Inspect"
                } else {
                    "^Y:Once ^X:Deny ^E:View"
                };
                card_lines.push(Line::from(Span::styled(
                    approval_action_line(base, approval_count, inner_width),
                    self.theme.success_bold(),
                )));
            } else if inner_height == 1 {
                let text = if inner_width >= 32 {
                    "! ^E: inspect  [Ctrl+X] Deny"
                } else {
                    "^X:Deny ^E:View"
                };
                card_lines.push(Line::from(Span::styled(
                    approval_action_line(text, approval_count, inner_width),
                    self.theme.warning_bold(),
                )));
            } else {
                let shown_rows = content_rows.saturating_sub(1);
                card_lines.extend(all_lines.iter().take(shown_rows).cloned());
                let hidden = &all_lines[shown_rows..];
                let hidden_lines = hidden.len();
                let hidden_chars: usize = hidden
                    .iter()
                    .map(|l| l.to_string().chars().count())
                    .sum::<usize>()
                    .max(1);
                card_lines.push(Line::from(Span::styled(
                    truncate_single_line(
                        &format!(
                            "... ({hidden_lines} lines, {hidden_chars} more chars hidden — Ctrl+E to review)"
                        ),
                        chunks[2].width.saturating_sub(2),
                    ),
                    self.theme.warning(),
                )));
                let blocked_text = if inner_width >= 58 {
                    "! Ctrl+E: inspect full request to approve  [Ctrl+X] Deny"
                } else if inner_width >= 36 {
                    "! ^E: inspect to approve  ^X: Deny"
                } else {
                    "^X:Deny ^E:Inspect"
                };
                card_lines.push(Line::from(Span::styled(
                    approval_action_line(blocked_text, approval_count, inner_width),
                    self.theme.warning_bold(),
                )));
            }

            let title = if approval_count > 1 {
                format!(
                    "[APPROVAL] Permission Required ({} of {})",
                    self.selected_approval + 1,
                    approval_count
                )
            } else {
                "[APPROVAL] Permission Required".to_string()
            };
            let card = Paragraph::new(card_lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(self.theme.border_warning())
                    .title(title),
            );
            frame.render_widget(card, chunks[2]);
        } else {
            self.approval_fully_shown.set(false);
        }

        // 4. Multi-line bottom composer
        let viewport_rows = usize::from(chunks[3].height.saturating_sub(2));
        let scroll_top = composer::compute_scroll_top(
            self.composer_scroll.get(),
            composer_layout.cursor_row,
            composer_layout.rows.len(),
            viewport_rows,
        );
        self.composer_scroll.set(scroll_top);

        let visible_lines: Vec<Line<'_>> = composer_layout
            .rows
            .iter()
            .skip(scroll_top)
            .take(viewport_rows)
            .map(|row| Line::from(row.as_str()))
            .collect();
        let composer_border = if self.active_modal == ActiveModal::None {
            self.theme.border_focus()
        } else {
            self.theme.text()
        };
        let composer_title = composer::format_title(
            composer_inner_width,
            self.agent_state != "idle",
            composer_layout.cursor_row,
            composer_layout.rows.len(),
            viewport_rows,
        );
        let input_widget = Paragraph::new(visible_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(composer_border)
                .title(composer_title),
        );
        frame.render_widget(input_widget, chunks[3]);

        // 5. Context-sensitive bottom controls bar (1 line)
        self.render_controls_bar(frame, chunks[4]);

        // Place cursor at the active editing position when no modal is open.
        if self.active_modal == ActiveModal::None && composer_inner_width > 0 && viewport_rows > 0 {
            let visible_row = composer_layout.cursor_row.saturating_sub(scroll_top);
            if visible_row < viewport_rows {
                let cursor_col = composer_layout
                    .cursor_col
                    .min(composer_inner_width.saturating_sub(1));
                let cursor_x = chunks[3]
                    .x
                    .saturating_add(1)
                    .saturating_add(u16::try_from(cursor_col).unwrap_or(0));
                let cursor_y = chunks[3]
                    .y
                    .saturating_add(1)
                    .saturating_add(u16::try_from(visible_row).unwrap_or(0));
                frame.set_cursor_position((cursor_x, cursor_y));
            }
        }

        // 6. Centered modal overlay (rendered above the bottom controls bar)
        let modal_bounds = Rect {
            height: area.height.saturating_sub(footer_height),
            ..area
        };
        match self.active_modal {
            ActiveModal::None => {}
            ActiveModal::Sessions { selected } => {
                self.render_sessions_modal(frame, modal_bounds, selected);
            }
            ActiveModal::ModelMode { selected } => {
                self.render_model_mode_modal(frame, modal_bounds, selected);
            }
            ActiveModal::Trust { scroll } => self.render_trust_modal(frame, modal_bounds, scroll),
            ActiveModal::PermissionReview { scroll } => {
                self.render_permission_review_modal(frame, modal_bounds, scroll);
            }
            ActiveModal::Rewind { selected, confirm } => {
                self.render_rewind_modal(frame, modal_bounds, selected, confirm);
            }
            ActiveModal::DiffReview => {
                let area = modal_rect(90, 80, modal_bounds);
                self.diff_review.render_with_theme(frame, area, self.theme);
            }
            ActiveModal::Handoff { selected } => {
                self.render_handoff_modal(frame, modal_bounds, selected);
            }
            ActiveModal::ConfirmRetry => self.render_confirm_retry_modal(frame, modal_bounds),
            ActiveModal::Queue => {
                let area = modal_rect(90, 80, modal_bounds);
                self.queue_drawer.render_with_theme(frame, area, self.theme);
            }
            ActiveModal::Settings => {
                // A small terminal has no room for a margin.
                let area = if modal_bounds.width < 100 || modal_bounds.height < 29 {
                    modal_bounds
                } else {
                    centered_rect(90, 90, modal_bounds)
                };
                let context =
                    settings_context(&self.session_id, &self.trust, &self.provider_health);
                self.settings.render(
                    frame,
                    area,
                    context,
                    self.pending_approvals.len(),
                    self.theme,
                );
            }
            ActiveModal::Help { scroll } => {
                self.render_help_modal(frame, modal_bounds, scroll);
            }
            ActiveModal::ToolInspector {
                selected,
                detail_scroll,
            } => {
                self.render_tool_inspector_modal(frame, modal_bounds, selected, detail_scroll);
            }
            ActiveModal::ProviderLogin => {
                // Pending permission prompts keep priority over the login modal.
                if self.pending_approvals.is_empty() {
                    let area = modal_rect(80, 60, modal_bounds);
                    self.provider_login.render(frame, area, self.theme);
                }
            }
        }
    }

    fn render_small_terminal_fallback(&self, frame: &mut Frame, area: Rect) {
        // Never allow approving hidden memory content while the fallback is shown.
        self.approval_fully_shown.set(false);
        if area.width == 0 || area.height == 0 {
            return;
        }

        let mut lines = if !self.pending_approvals.is_empty() && area.height <= 3 {
            let deny_hint = if area.width < 26 {
                "^X:Deny ^C:Quit"
            } else {
                "[Ctrl+X] Deny | ^C:Quit"
            };
            vec![
                Line::from(Span::styled(deny_hint, self.theme.success_bold())),
                Line::from(Span::styled(
                    "enlarge to approve",
                    self.theme.warning_bold(),
                )),
            ]
        } else if !self.pending_approvals.is_empty() && area.height <= 7 {
            let deny_hint = if area.width < 24 {
                "^X:Deny ^C:Quit"
            } else {
                "[Ctrl+X] Deny | Ctrl+C: detach"
            };
            vec![
                Line::from(Span::styled(
                    format!("Too small ({}x{})", area.width, area.height),
                    self.theme.warning_bold(),
                )),
                Line::from(Span::styled(deny_hint, self.theme.success_bold())),
                Line::from(Span::styled(
                    "enlarge to approve",
                    self.theme.warning_bold(),
                )),
            ]
        } else {
            let mut lines = vec![
                Line::from(Span::styled(
                    format!("Terminal too small ({}x{})", area.width, area.height),
                    self.theme.warning_bold(),
                )),
                Line::from(Span::styled(
                    format!("Min size: {MIN_TERMINAL_WIDTH}x{MIN_TERMINAL_HEIGHT}"),
                    self.theme.detail(),
                )),
            ];

            if !self.pending_approvals.is_empty() {
                lines.push(Line::from(Span::styled(
                    "enlarge the window to approve",
                    self.theme.warning_bold(),
                )));
                let deny_hint = if area.width < 24 {
                    "^X:Deny ^C:Quit"
                } else {
                    "[Ctrl+X] Deny | Ctrl+C: detach"
                };
                lines.push(Line::from(Span::styled(
                    deny_hint,
                    self.theme.success_bold(),
                )));
            } else if area.width >= 32 {
                lines.push(Line::from(Span::styled(
                    "Resize or press Ctrl+C to detach",
                    self.theme.muted(),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    "Ctrl+C: detach",
                    self.theme.muted(),
                )));
            }
            lines
        };

        if !self.input.is_empty() || self.active_modal != ActiveModal::None {
            lines.push(Line::from(Span::styled(
                "Draft & session state preserved",
                self.theme.muted(),
            )));
        }

        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: true });
        if area.width >= 16 && area.height >= 5 {
            let title = if area.width >= 20 {
                "Zeal — Resize"
            } else {
                "Zeal"
            };
            let widget = paragraph.block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(self.theme.border_warning())
                    .title(title),
            );
            frame.render_widget(widget, area);
        } else {
            frame.render_widget(paragraph, area);
        }
    }

    fn render_controls_bar(&self, frame: &mut Frame, area: Rect) {
        let width = area.width;
        let help_key = self.shortcuts.label(TuiShortcutAction::Help);
        let sessions_key = self.shortcuts.label(TuiShortcutAction::Sessions);
        let settings_key = self.shortcuts.label(TuiShortcutAction::Settings);
        // A pending approval hides the sign-in modal and takes the keys.
        let modal = match self.active_modal {
            ActiveModal::ProviderLogin if !self.pending_approvals.is_empty() => ActiveModal::None,
            other => other,
        };
        let text: String = match modal {
            ActiveModal::None if self.is_disconnected() => {
                if self.reconnecting {
                    "Reconnecting… | Ctrl+C: quit".to_string()
                } else {
                    "Enter: reconnect | Ctrl+C: quit".to_string()
                }
            }
            ActiveModal::None => match self.pending_approval() {
                Some(pending) if !pending.allows_session() => {
                    if width >= 72 {
                        format!(
                            "Ctrl+E: inspect | Ctrl+Y: allow once | Ctrl+X: deny | {help_key} /help | Ctrl+C: detach"
                        )
                    } else {
                        "^E:inspect ^Y:allow ^X:deny ^C:detach".to_string()
                    }
                }
                Some(_) => {
                    if width >= 92 {
                        format!(
                            "Ctrl+E: inspect | Ctrl+Y: allow once | Ctrl+A: session | Ctrl+X: deny | {help_key} /help | Ctrl+C: detach"
                        )
                    } else if width >= 62 {
                        "^E: inspect | ^Y: once | ^A: session | ^X: deny | ^C: detach".to_string()
                    } else {
                        "^E:inspect ^Y/^A/^X:decide ^C:detach".to_string()
                    }
                }
                None => {
                    if width >= 110 {
                        format!(
                            "Enter: send | Alt+Enter: newline | Esc: cancel | /: commands | {help_key} /help | {sessions_key}: sessions | Ctrl+C: detach"
                        )
                    } else if width >= 74 {
                        format!(
                            "Enter: send | Esc: cancel | {help_key} /help | {sessions_key}: sessions | Ctrl+C: detach"
                        )
                    } else if width >= 54 {
                        format!("Enter: send | Esc: cancel | {help_key} /help | Ctrl+C: detach")
                    } else {
                        "Enter:send Esc:cancel /help ^C:detach".to_string()
                    }
                }
            },
            ActiveModal::Help { .. } => {
                if width >= 60 {
                    format!("Up/Down/PgUp/PgDn: scroll | Esc/{help_key}/q: close | Ctrl+C: detach")
                } else {
                    "Up/Dn:scroll | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::ToolInspector { .. } => {
                if width >= 64 {
                    "Up/Down: select | [/]: scroll output | m: load more | Esc/q: close".to_string()
                } else {
                    "Up/Dn:sel | m:more | Esc:close".to_string()
                }
            }
            ActiveModal::Sessions { .. } => {
                if width >= 62 {
                    "Up/Down: select | Enter: switch | Esc: close | Ctrl+C: detach".to_string()
                } else {
                    "Enter:switch | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::ModelMode { .. } => {
                if width >= 60 {
                    "Up/Down: select | Enter: apply | Esc: close | Ctrl+C: detach".to_string()
                } else {
                    "Enter:apply | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::Handoff { .. } => {
                if width >= 62 {
                    "Up/Down: select | Enter: switch | Esc: close | Ctrl+C: detach".to_string()
                } else {
                    "Enter:switch | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::Rewind { confirm: true, .. } => {
                if width >= 54 {
                    "Enter: confirm rewind | Esc: back | Ctrl+C: detach".to_string()
                } else {
                    "Enter:rewind | Esc:back | ^C:detach".to_string()
                }
            }
            ActiveModal::Rewind { confirm: false, .. } => {
                if width >= 62 {
                    "Up/Down: select | Enter: choose | Esc: close | Ctrl+C: detach".to_string()
                } else {
                    "Enter:choose | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::Trust { .. } => {
                if width >= 62 {
                    "Up/Down: scroll | Ctrl+Y: trust | Esc: close | Ctrl+C: detach".to_string()
                } else {
                    "Ctrl+Y:trust | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::PermissionReview { .. } => {
                if width >= 88 {
                    "Up/Down/PgUp/PgDn/End: scroll | Ctrl+Y: once | Ctrl+A: session | Ctrl+X: deny | Esc: close"
                        .to_string()
                } else if width >= 56 {
                    "Scroll to end | ^Y:once ^A:session ^X:deny | Esc:close".to_string()
                } else {
                    "Scroll | ^Y/^A/^X | Esc:close".to_string()
                }
            }
            ActiveModal::DiffReview => {
                if width >= 78 {
                    "Space: toggle | m: apply | x: remove | r: review | Esc: close | Ctrl+C: detach"
                        .to_string()
                } else if width >= 54 {
                    "Space/m/x/r | Esc: close | Ctrl+C: detach".to_string()
                } else {
                    "Space/m/x | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::ConfirmRetry => {
                if width >= 60 {
                    "c: continue instead | r: retry anyway | Esc: close | Ctrl+C: detach"
                        .to_string()
                } else {
                    "c:continue r:retry Esc:close".to_string()
                }
            }
            ActiveModal::ProviderLogin => self.provider_login.controls_bar_text(width),
            ActiveModal::Queue => {
                if width >= 60 {
                    "Enter: open | c: cancel task | Esc: close | Ctrl+C: detach".to_string()
                } else {
                    "Enter/c | Esc:close | ^C:detach".to_string()
                }
            }
            ActiveModal::Settings => {
                if width >= 60 {
                    format!("Tab: switch | Esc: close | {settings_key}: toggle | Ctrl+C: detach")
                } else {
                    "Tab | Esc:close | ^C:detach".to_string()
                }
            }
        };
        let bar = Paragraph::new(truncate_single_line(&text, width)).style(self.theme.detail());
        frame.render_widget(bar, area);
    }

    fn build_transcript_lines(&self) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for item in &self.items {
            match item {
                TranscriptItem::User { content, seq } => {
                    let label = if self.queued_messages.contains(*seq) {
                        "You [queued]: "
                    } else {
                        "You: "
                    };
                    for (idx, part) in content.split('\n').enumerate() {
                        if idx == 0 {
                            lines.push(Line::from(vec![
                                Span::styled(label.to_string(), self.theme.success_bold()),
                                Span::raw(part.to_string()),
                            ]));
                        } else {
                            lines.push(Line::from(Span::raw(part.to_string())));
                        }
                    }
                }
                TranscriptItem::Assistant(content) => {
                    let md_lines = render_markdown_lines_with_theme(content, self.theme);
                    for (idx, mut md_line) in md_lines.into_iter().enumerate() {
                        if idx == 0 {
                            md_line.spans.insert(
                                0,
                                Span::styled("Zeal: ".to_string(), self.theme.accent_bold()),
                            );
                        }
                        lines.push(md_line);
                    }
                }
                TranscriptItem::Thinking(content) => {
                    for (idx, part) in content.split('\n').enumerate() {
                        let text = if idx == 0 {
                            format!("Thinking: {part}")
                        } else {
                            format!("  {part}")
                        };
                        lines.push(Line::from(Span::styled(text, self.theme.muted())));
                    }
                }
                TranscriptItem::System(content) => {
                    for (idx, part) in content.split('\n').enumerate() {
                        if idx == 0 {
                            lines.push(Line::from(vec![
                                Span::styled("System: ".to_string(), self.theme.warning_bold()),
                                Span::raw(part.to_string()),
                            ]));
                        } else {
                            lines.push(Line::from(Span::raw(part.to_string())));
                        }
                    }
                }
                TranscriptItem::ToolGroup(group) => {
                    let dur_suffix = group
                        .total_duration_ms()
                        .map(|ms| format!(" ({})", format_tui_duration_ms(ms)))
                        .unwrap_or_default();
                    let header_style = if group.has_error() {
                        self.theme.error()
                    } else {
                        self.theme.muted()
                    };
                    if group.expanded {
                        lines.push(Line::from(Span::styled(
                            format!(
                                "v {}{dur_suffix} [Ctrl+O collapse | /tools inspect]",
                                group.summary_label()
                            ),
                            header_style,
                        )));
                        let mut i = 0;
                        while i < group.items.len() {
                            let is_routine = |t: &ToolActivity| {
                                t.kind.is_exploration()
                                    && t.status == zeal_protocol::ToolCallStatus::Completed
                            };
                            if is_routine(&group.items[i]) {
                                let start = i;
                                let mut reads = 0usize;
                                let mut searches = 0usize;
                                while i < group.items.len() && is_routine(&group.items[i]) {
                                    if group.items[i].kind == TuiToolKind::Read {
                                        reads += 1;
                                    } else {
                                        searches += 1;
                                    }
                                    i += 1;
                                }
                                if i - start >= 3 {
                                    let mut parts = Vec::new();
                                    if reads > 0 {
                                        parts.push(format!(
                                            "{reads} {}",
                                            if reads == 1 {
                                                "file read"
                                            } else {
                                                "files read"
                                            }
                                        ));
                                    }
                                    if searches > 0 {
                                        parts.push(format!(
                                            "{searches} {}",
                                            if searches == 1 { "search" } else { "searches" }
                                        ));
                                    }
                                    lines.push(Line::from(Span::styled(
                                        format!(
                                            "  · Explored {} items ({}) [/tools to inspect]",
                                            i - start,
                                            parts.join(" · ")
                                        ),
                                        self.theme.muted(),
                                    )));
                                    continue;
                                }
                                i = start;
                            }
                            let tool = &group.items[i];
                            let status_style = match tool.status {
                                zeal_protocol::ToolCallStatus::Running => self.theme.warning(),
                                zeal_protocol::ToolCallStatus::Completed => self.theme.success(),
                                zeal_protocol::ToolCallStatus::Cancelled => self.theme.muted(),
                                zeal_protocol::ToolCallStatus::Denied => self.theme.warning_bold(),
                                zeal_protocol::ToolCallStatus::Failed => self.theme.error(),
                            };
                            let dur = tool
                                .duration_ms
                                .map(|ms| format!(" ({})", format_tui_duration_ms(ms)))
                                .unwrap_or_default();
                            let target_part = if tool.target.is_empty() {
                                String::new()
                            } else {
                                format!(" {}", tool.target)
                            };
                            let summary_part = tool
                                .result_summary
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .map(|s| format!(" — {s}"))
                                .unwrap_or_default();
                            lines.push(Line::from(vec![
                                Span::styled(format!("  {} ", tool.status_token()), status_style),
                                Span::styled(tool.tool_name.clone(), self.theme.bold()),
                                Span::raw(format!("{target_part}{summary_part}{dur}")),
                            ]));
                            if !tool.output.is_empty() {
                                let preview_lines: Vec<&str> =
                                    tool.output.lines().take(3).collect();
                                for pl in &preview_lines {
                                    lines.push(Line::from(Span::styled(
                                        format!("      {pl}"),
                                        self.theme.muted(),
                                    )));
                                }
                                if tool.output.lines().count() > 3
                                    || tool.has_more_output
                                    || tool.truncated_at_capture
                                {
                                    lines.push(Line::from(Span::styled(
                                        "      ... [truncated: /tools to inspect]",
                                        self.theme.muted(),
                                    )));
                                }
                            }
                            i += 1;
                        }
                    } else {
                        let tool_key = self.shortcuts.label(TuiShortcutAction::ToolTree);
                        lines.push(Line::from(Span::styled(
                            format!(
                                "> {}{dur_suffix} [{tool_key} | /tools]",
                                group.summary_label()
                            ),
                            header_style,
                        )));
                        // Keep actionable errors and denials visible even when collapsed.
                        for tool in group.items.iter().filter(|t| t.is_error()) {
                            let dur = tool
                                .duration_ms
                                .map(|ms| format!(" ({})", format_tui_duration_ms(ms)))
                                .unwrap_or_default();
                            let msg = tool
                                .result_summary
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .unwrap_or(tool.status_token());
                            let target = if tool.target.is_empty() {
                                tool.tool_name.clone()
                            } else {
                                format!("{} {}", tool.tool_name, tool.target)
                            };
                            let err_style = if tool.status == zeal_protocol::ToolCallStatus::Denied
                            {
                                self.theme.warning_bold()
                            } else {
                                self.theme.error()
                            };
                            lines.push(Line::from(Span::styled(
                                format!("  ! {} {target} — {msg}{dur}", tool.status_token()),
                                err_style,
                            )));
                        }
                    }
                }
                TranscriptItem::TurnSummary(summary) => {
                    self.push_turn_summary_lines(summary, &mut lines);
                }
                TranscriptItem::Recovery(failed) => {
                    let actionable = self
                        .actionable_recovery()
                        .is_some_and(|current| current.turn_seq == failed.turn_seq);
                    self.push_recovery_lines(failed, actionable, &mut lines);
                }
            }
        }
        lines
    }

    fn push_recovery_lines(
        &self,
        failed: &FailedTurn,
        actionable: bool,
        lines: &mut Vec<Line<'static>>,
    ) {
        let mut heading = format!("[!] {}", failed.kind.title());
        if let Some(explanation) = failed.kind.explanation() {
            heading.push_str(&format!(": {explanation}"));
        }
        lines.push(Line::from(Span::styled(heading, self.theme.warning_bold())));
        let reason = escape_untrusted(&failed.reason);
        for part in reason.split('\n').filter(|part| !part.trim().is_empty()) {
            lines.push(Line::from(format!("    {part}")));
        }
        if let Some(hint) = &failed.hint {
            lines.push(Line::from(format!("    {}", escape_untrusted(hint))));
        }
        if let Some(reset) = failed.reset_at_unix {
            lines.push(Line::from(format!("    {}", reset_text(reset, unix_now()))));
        }
        if failed.had_side_effects {
            lines.push(Line::from(format!("    {}", side_effect_text(failed))));
        }
        if actionable {
            let mut actions = Vec::new();
            if failed.kind == zeal_protocol::TurnFailureKind::Auth {
                let account = self
                    .account_label()
                    .map(|name| format!(" {name}"))
                    .unwrap_or_default();
                if matches!(
                    self.active_backend,
                    BackendKind::Claude | BackendKind::Codex
                ) {
                    actions.push(format!(
                        "/login {}{account}: sign in again",
                        self.active_backend.as_str()
                    ));
                }
            }
            if failed.can_continue() {
                actions.push("/continue: go on from here".to_string());
            }
            actions.push("/retry: send the message again".to_string());
            actions.push("/handoff: use another provider".to_string());
            lines.push(Line::from(Span::styled(
                format!("    {}", actions.join(" | ")),
                self.theme.accent_bold(),
            )));
        }
    }

    fn render_confirm_retry_modal(&self, frame: &mut Frame, bounds: Rect) {
        let Some(failed) = self.actionable_recovery() else {
            return;
        };
        let area = modal_rect(80, 60, bounds);
        frame.render_widget(Clear, area);
        let lines = vec![
            Line::from(side_effect_text(failed)),
            Line::from("A retry sends your message again, so this work can happen twice."),
            Line::from(""),
            Line::from("c    Continue instead: the agent goes on from where it stopped"),
            Line::from("r    Retry anyway"),
            Line::from("Esc  Close"),
        ];
        let modal = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(self.theme.border_warning())
                .title("Retry this message?"),
        );
        frame.render_widget(modal, area);
    }

    fn push_turn_summary_lines(
        &self,
        summary: &zeal_protocol::TurnSummary,
        lines: &mut Vec<Line<'static>>,
    ) {
        use zeal_protocol::{
            TurnCategoryStatus, TurnChangesScope, TurnCheckKind, TurnCheckOutcome, TurnOutcome,
            TurnPullRequestSource,
        };

        let mut meta = Vec::new();
        if !summary.models.is_empty() {
            let joined = summary
                .models
                .iter()
                .map(|m| escape_untrusted(m))
                .filter(|m| !m.is_empty())
                .collect::<Vec<_>>()
                .join(" → ");
            if !joined.is_empty() {
                meta.push(joined);
            }
        }
        if let Some(ms) = summary.elapsed_ms {
            meta.push(format_tui_duration_ms(ms));
        }
        if let Some(total) = summary.usage.total_tokens() {
            if total >= 1_000_000 {
                meta.push(format!("{:.1}M tok", total as f64 / 1_000_000.0));
            } else if total >= 1_000 {
                meta.push(format!("{:.1}k tok", total as f64 / 1_000.0));
            } else {
                meta.push(format!("{total} tok"));
            }
        }
        if let Some(micros) = summary.usage.cost_micros
            && micros > 0
        {
            let dollars = micros as f64 / 1_000_000.0;
            if dollars < 0.01 {
                meta.push(format!("Est. ${dollars:.3}"));
            } else {
                meta.push(format!("Est. ${dollars:.2}"));
            }
        }

        // Ordinary completed chat reply: single quiet muted line.
        if !summary.is_meaningful_coding_turn() && summary.outcome == TurnOutcome::Completed {
            if !meta.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("  ─ {}", meta.join(" · ")),
                    self.theme.muted(),
                )));
            }
            return;
        }

        let (outcome_word, outcome_style) = match summary.outcome {
            TurnOutcome::Completed => {
                if summary.has_failed_checks() {
                    ("Completed", self.theme.warning_bold())
                } else {
                    ("Completed", self.theme.success_bold())
                }
            }
            TurnOutcome::Failed => ("Failed", self.theme.error()),
            TurnOutcome::Cancelled => ("Cancelled", self.theme.muted()),
            TurnOutcome::Interrupted => ("Interrupted", self.theme.warning_bold()),
        };

        let mut header_parts = Vec::new();
        if !meta.is_empty() {
            header_parts.push(meta.join(" · "));
        }
        match &summary.changes.scope {
            TurnChangesScope::Unavailable { .. } => {
                header_parts.push("diff unavailable".to_string());
            }
            _ if summary.changes.total_files > 0 => {
                let noun = if summary.changes.total_files == 1 {
                    "file"
                } else {
                    "files"
                };
                header_parts.push(format!(
                    "{} {noun} (+{} -{})",
                    summary.changes.total_files,
                    summary.changes.total_added,
                    summary.changes.total_removed
                ));
            }
            _ => {}
        }
        let header_suffix = if header_parts.is_empty() {
            String::new()
        } else {
            format!(" · {}", header_parts.join(" · "))
        };
        lines.push(Line::from(vec![
            Span::styled("─ Turn [".to_string(), self.theme.muted()),
            Span::styled(outcome_word.to_string(), outcome_style),
            Span::styled(format!("]{header_suffix}"), self.theme.muted()),
        ]));

        if let Some(reason) = &summary.reason {
            let reason_style = if summary.outcome == TurnOutcome::Failed {
                self.theme.error()
            } else {
                self.theme.warning()
            };
            lines.push(Line::from(Span::styled(
                format!("  Reason: {reason}"),
                reason_style,
            )));
        }

        // Verification checks line (shown when checks ran or files changed).
        if !summary.checks.is_empty() || summary.changes.total_files > 0 {
            let cat_word = |status: TurnCategoryStatus| match status {
                TurnCategoryStatus::Passed => "PASS",
                TurnCategoryStatus::PassedStale => "PASS (STALE)",
                TurnCategoryStatus::Failed => "FAIL",
                TurnCategoryStatus::Aborted => "ABORTED",
                TurnCategoryStatus::Inconclusive => "UNKNOWN",
                TurnCategoryStatus::Unrun => "NOT RUN",
            };
            let mut check_text = format!(
                "  Checks: build {} · lint {} · test {}",
                cat_word(summary.category_status(TurnCheckKind::Build)),
                cat_word(summary.category_status(TurnCheckKind::Lint)),
                cat_word(summary.category_status(TurnCheckKind::Test)),
            );
            if let Some(failed) = summary
                .checks
                .iter()
                .find(|c| c.outcome == TurnCheckOutcome::Failed)
            {
                check_text.push_str(&format!(" ({})", failed.label));
            }
            let check_style = if summary.has_failed_checks() {
                self.theme.error()
            } else {
                self.theme.muted()
            };
            lines.push(Line::from(Span::styled(check_text, check_style)));
        }

        // Files & checkpoint line.
        let mut detail_parts = Vec::new();
        if !summary.changes.files.is_empty() {
            let preview: Vec<&str> = summary
                .changes
                .files
                .iter()
                .take(3)
                .map(|f| f.path.as_str())
                .collect();
            let extra = summary
                .changes
                .total_files
                .saturating_sub(preview.len() as u32);
            let mut files_str = format!("Files: {}", preview.join(", "));
            if extra > 0 {
                files_str.push_str(&format!(" (+{extra} more)"));
            }
            detail_parts.push(files_str);
        } else if let TurnChangesScope::Unavailable { reason } = &summary.changes.scope {
            detail_parts.push(format!("Changes: {reason}"));
        }
        if let Some(cp_id) = &summary.checkpoint_id {
            let short_id: String = cp_id.chars().take(12).collect();
            detail_parts.push(format!("Checkpoint: {short_id} [/rewind]"));
        } else if let Some(reason) = &summary.checkpoint_failed {
            detail_parts.push(format!("Checkpoint unavailable: {reason}"));
        }
        if !detail_parts.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("  {}", detail_parts.join(" · ")),
                self.theme.muted(),
            )));
        }

        // Associated PRs.
        for pr in &summary.pull_requests {
            let src = match pr.source {
                TurnPullRequestSource::Linked => "Linked",
                TurnPullRequestSource::ObservedInToolOutput => "From tool",
            };
            lines.push(Line::from(Span::styled(
                format!(
                    "  PR: {}/{}#{} ({src}) {}",
                    pr.owner,
                    pr.repo,
                    pr.number,
                    pr.url()
                ),
                self.theme.muted(),
            )));
        }
    }

    fn render_sessions_modal(&self, frame: &mut Frame, bounds: Rect, selected: usize) {
        let area = modal_rect(70, 60, bounds);
        frame.render_widget(Clear, area);

        let width = area.width.saturating_sub(2);
        let height = usize::from(area.height.saturating_sub(2)).max(1);
        let new_idx = self.sessions.len();
        let total = new_idx + 1;
        let selected = selected.min(new_idx);

        let lines: Vec<Line<'_>> = visible_window(total, selected, height)
            .map(|idx| {
                if let Some(sess) = self.sessions.get(idx) {
                    let marker = if idx == selected { "▶ " } else { "  " };
                    let style = if idx == selected {
                        self.theme.selected()
                    } else {
                        self.theme.text()
                    };
                    Line::from(Span::styled(format_session_row(marker, sess, width), style))
                } else {
                    let new_marker = if selected == new_idx { "▶ " } else { "  " };
                    let new_style = if selected == new_idx {
                        self.theme.selected()
                    } else {
                        self.theme.success()
                    };
                    let text = format!("{new_marker}+ New session");
                    Line::from(Span::styled(truncate_single_line(&text, width), new_style))
                }
            })
            .collect();

        let modal = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(self.theme.border_focus())
                .title("Sessions (Enter: switch | Esc: close)"),
        );
        frame.render_widget(modal, area);
    }

    fn render_rewind_modal(&self, frame: &mut Frame, bounds: Rect, selected: usize, confirm: bool) {
        let area = modal_rect(80, 60, bounds);
        frame.render_widget(Clear, area);

        let width = area.width.saturating_sub(2);
        let height = usize::from(area.height.saturating_sub(2)).max(1);
        let lines: Vec<Line<'_>> = match self.checkpoints.as_deref() {
            None => vec![Line::from("loading checkpoints…")],
            Some([]) => vec![Line::from("this session has no checkpoints yet")],
            Some(list) => {
                let selected = selected.min(list.len().saturating_sub(1));
                visible_window(list.len(), selected, height)
                    .map(|idx| {
                        let checkpoint = &list[idx];
                        let (marker, style) = if idx == selected {
                            if confirm {
                                ("▶ [CONFIRM] ", self.theme.selected_warning())
                            } else {
                                ("▶ ", self.theme.selected())
                            }
                        } else {
                            ("  ", self.theme.text())
                        };
                        let text = format!("{marker}{}", checkpoint_label(checkpoint));
                        Line::from(Span::styled(truncate_single_line(&text, width), style))
                    })
                    .collect()
            }
        };
        let (title, border_style) = if confirm {
            (
                "Rewind files and conversation to here? (Enter: rewind | Esc: back)",
                self.theme.border_warning(),
            )
        } else {
            (
                "Rewind (Enter: choose | Esc: close)",
                self.theme.border_focus(),
            )
        };
        let modal = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style)
                .title(title),
        );
        frame.render_widget(modal, area);
    }

    fn render_permission_review_modal(&self, frame: &mut Frame, bounds: Rect, scroll: usize) {
        let Some(pending) = self.pending_approval() else {
            return;
        };
        let area = if bounds.width < 64 || bounds.height < 18 {
            bounds
        } else {
            modal_rect(92, 86, bounds)
        };
        frame.render_widget(Clear, area);

        let inner_width = usize::from(area.width.saturating_sub(2));
        let inner_height = usize::from(area.height.saturating_sub(2));
        let body_height = inner_height.saturating_sub(1);
        let lines = approval_view::approval_lines(pending, inner_width, self.theme);
        let total_lines = lines.len();
        let max_scroll = total_lines.saturating_sub(body_height);
        self.approval_max_scroll.set(max_scroll);

        let scroll = scroll.min(max_scroll);
        let fits_width = approval_view::all_lines_fit_width(&lines, inner_width);
        if body_height > 0 && fits_width && scroll >= max_scroll {
            self.approval_fully_shown.set(true);
        }

        let mut visible: Vec<Line<'_>> = lines.into_iter().skip(scroll).take(body_height).collect();
        while visible.len() < body_height {
            visible.push(Line::from(""));
        }

        let approval_count = self.pending_approvals.len();
        if inner_height > 0 {
            let (footer_text, footer_style) = if self.approval_fully_shown.get() {
                let base = if pending.allows_session() {
                    if inner_width >= 74 {
                        "[Ctrl+Y] Allow once  [Ctrl+A] Allow session  [Ctrl+X] Deny  [Esc] Close"
                    } else if inner_width >= 48 {
                        "^Y:Once ^A:Session ^X:Deny Esc:Close"
                    } else {
                        "^X:Deny ^Y:Once ^A:Sess Esc"
                    }
                } else if inner_width >= 52 {
                    "[Ctrl+Y] Allow once  [Ctrl+X] Deny  [Esc] Close"
                } else {
                    "^X:Deny ^Y:Once Esc:Close"
                };
                (
                    approval_action_line(base, approval_count, inner_width),
                    self.theme.success_bold(),
                )
            } else {
                let base = if inner_width >= 70 {
                    "Scroll to end (Down/PgDn/End) to approve  [Ctrl+X] Deny  [Esc] Close"
                } else if inner_width >= 46 {
                    "Scroll to end to approve  ^X:Deny  Esc:Close"
                } else {
                    "^X:Deny | Scroll to end | Esc"
                };
                (
                    approval_action_line(base, approval_count, inner_width),
                    self.theme.warning_bold(),
                )
            };
            visible.push(Line::from(Span::styled(
                truncate_single_line(&footer_text, area.width.saturating_sub(2)),
                footer_style,
            )));
        }

        let first_shown = if total_lines == 0 { 0 } else { scroll + 1 };
        let last_shown = scroll.saturating_add(body_height).min(total_lines);
        let title = if approval_count > 1 {
            format!(
                "[APPROVAL] Permission Review ({} of {}) — Lines {first_shown}-{last_shown}/{total_lines}",
                self.selected_approval + 1,
                approval_count
            )
        } else {
            format!("[APPROVAL] Permission Review — Lines {first_shown}-{last_shown}/{total_lines}")
        };
        let modal = Paragraph::new(visible).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(self.theme.border_warning())
                .title(title),
        );
        frame.render_widget(modal, area);
    }

    fn render_trust_modal(&self, frame: &mut Frame, bounds: Rect, scroll: usize) {
        let Some(review) = &self.trust else { return };
        let area = modal_rect(90, 80, bounds);
        frame.render_widget(Clear, area);

        let width = usize::from(area.width.saturating_sub(2));
        let height = usize::from(area.height.saturating_sub(2));
        let lines = review.lines(width, self.theme);
        let max_scroll = lines.len().saturating_sub(height);
        self.trust_max_scroll.set(max_scroll);
        let scroll = scroll.min(max_scroll);
        if scroll == max_scroll && height > 0 {
            self.trust_fully_shown.set(true);
        }
        let visible: Vec<Line<'_>> = lines.into_iter().skip(scroll).take(height).collect();
        let action = match review.grantable_sha256() {
            None => "",
            Some(_) if self.trust_fully_shown.get() => " | Ctrl+Y: trust",
            Some(_) => " | read to the end to trust",
        };
        let modal = Paragraph::new(visible).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(self.theme.border_warning())
                .title(format!(
                    "[APPROVAL] Workspace Trust (Up/Down: scroll{action} | Esc: close)"
                )),
        );
        frame.render_widget(modal, area);
    }

    fn render_model_mode_modal(&self, frame: &mut Frame, bounds: Rect, selected: usize) {
        let choices = self.model_mode_choices();
        let area = modal_rect(72, 58, bounds);
        frame.render_widget(Clear, area);

        let width = area.width.saturating_sub(2);
        let height = usize::from(area.height.saturating_sub(2)).max(1);
        let selected = selected.min(choices.len().saturating_sub(1));

        let mut lines = Vec::new();
        let mut choice_budget = height;
        if let Some(notice) = &self.startup_guidance_notice
            && height > 2
        {
            lines.push(Line::from(Span::styled(
                truncate_single_line(&format!("[WARN] {notice}"), width),
                self.theme.warning_bold(),
            )));
            lines.push(Line::from(""));
            choice_budget = height.saturating_sub(2);
        }
        for idx in visible_window(choices.len(), selected, choice_budget) {
            let choice = &choices[idx];
            let marker = if idx == selected { "▶ " } else { "  " };
            let status = if choice.is_active {
                " [active]"
            } else {
                match choice.available {
                    Some(true) => self
                        .sign_in_problem(&choice.option)
                        .unwrap_or(" [available]"),
                    Some(false) => " [unavailable]",
                    None => "",
                }
            };
            let style = if idx == selected {
                self.theme.selected()
            } else if choice.available == Some(false) {
                self.theme.muted()
            } else {
                self.theme.text()
            };
            let text = format!("{marker}{}{status}", choice.label);
            lines.push(Line::from(Span::styled(
                truncate_single_line(&text, width),
                style,
            )));
        }

        let modal = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(self.theme.border_focus())
                .title("Mode / Backend (Enter: use | d: use & default | Esc: close)"),
        );
        frame.render_widget(modal, area);
    }

    fn render_handoff_modal(&self, frame: &mut Frame, bounds: Rect, selected: usize) {
        let area = modal_rect(60, 45, bounds);
        frame.render_widget(Clear, area);

        let width = area.width.saturating_sub(2);
        let height = usize::from(area.height.saturating_sub(2)).max(1);
        let selected = selected.min(HANDOFF_OPTIONS.len().saturating_sub(1));
        let lines: Vec<Line<'_>> = visible_window(HANDOFF_OPTIONS.len(), selected, height)
            .map(|idx| {
                let opt = &HANDOFF_OPTIONS[idx];
                let marker = if idx == selected { "▶ " } else { "  " };
                let style = if idx == selected {
                    self.theme.selected()
                } else {
                    self.theme.text()
                };
                let text = format!("{marker}{}", opt.label);
                Line::from(Span::styled(truncate_single_line(&text, width), style))
            })
            .collect();

        let modal = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(self.theme.border_focus())
                .title("Handoff Session (Enter: switch | Esc: close)"),
        );
        frame.render_widget(modal, area);
    }

    fn render_help_modal(&self, frame: &mut Frame, bounds: Rect, scroll: usize) {
        let area = modal_rect(80, 80, bounds);
        frame.render_widget(Clear, area);

        let inner_width = area.width.saturating_sub(2);
        let lines = self.help_lines(usize::from(inner_width));
        let inner_height = usize::from(area.height.saturating_sub(2));
        let wrapped_total = usize::from(wrapped_line_count(&lines, inner_width));
        let max_scroll = wrapped_total.saturating_sub(inner_height);
        self.help_max_scroll.set(max_scroll);
        let scroll = u16::try_from(scroll.min(max_scroll)).unwrap_or(u16::MAX);

        let title = if area.width >= 48 {
            "Help — Shortcuts & Commands (Esc: close)"
        } else {
            "Help (Esc: close)"
        };
        let modal = Paragraph::new(lines)
            .scroll((scroll, 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(self.theme.border_focus())
                    .title(title),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(modal, area);
    }

    fn render_tool_inspector_modal(
        &self,
        frame: &mut Frame,
        bounds: Rect,
        selected: usize,
        detail_scroll: usize,
    ) {
        let area = modal_rect(86, 84, bounds);
        frame.render_widget(Clear, area);

        let tools = self.all_tool_calls();
        if tools.is_empty() {
            let empty = Paragraph::new(vec![Line::from(Span::styled(
                "No tool calls in this session yet.",
                self.theme.muted(),
            ))])
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(self.theme.border_focus())
                    .title("Tool Inspector (Esc: close)"),
            );
            frame.render_widget(empty, area);
            return;
        }

        let selected = selected.min(tools.len().saturating_sub(1));
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(area);

        // Top list of calls.
        let list_height = usize::from(split[0].height.saturating_sub(2)).max(1);
        let list_width = split[0].width.saturating_sub(2);
        let list_lines: Vec<Line<'_>> = visible_window(tools.len(), selected, list_height)
            .map(|idx| {
                let t = tools[idx];
                let marker = if idx == selected { "▶ " } else { "  " };
                let dur = t
                    .duration_ms
                    .map(|ms| format!(" ({})", format_tui_duration_ms(ms)))
                    .unwrap_or_default();
                let target = if t.target.is_empty() {
                    String::new()
                } else {
                    format!(" {}", t.target)
                };
                let row = format!("{marker}{} {}{target}{dur}", t.status_token(), t.tool_name);
                let style = if idx == selected {
                    self.theme.selected()
                } else if t.is_error() {
                    self.theme.error()
                } else {
                    self.theme.text()
                };
                Line::from(Span::styled(truncate_single_line(&row, list_width), style))
            })
            .collect();
        let list_widget = Paragraph::new(list_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(self.theme.border_focus())
                .title(format!(
                    "Tool Calls ({}/{}) — Up/Down select, Esc close",
                    selected + 1,
                    tools.len()
                )),
        );
        frame.render_widget(list_widget, split[0]);

        // Bottom detail pane for the selected call.
        let t = tools[selected];
        let mut detail_lines: Vec<Line<'static>> = Vec::new();
        let dur = t
            .duration_ms
            .map(format_tui_duration_ms)
            .unwrap_or_else(|| "—".to_string());
        detail_lines.push(Line::from(vec![
            Span::styled(format!("{} ", t.status_token()), self.theme.bold()),
            Span::styled(t.tool_name.clone(), self.theme.bold()),
            Span::styled(format!("  duration: {dur}"), self.theme.muted()),
        ]));
        if let Some(detail) = &t.detail {
            for line in detail.lines() {
                detail_lines.push(Line::from(Span::raw(line.to_string())));
            }
        } else if !t.target.is_empty() {
            detail_lines.push(Line::from(Span::raw(format!("target: {}", t.target))));
        }
        if let Some(summary) = &t.result_summary {
            detail_lines.push(Line::from(Span::styled(
                format!("result: {summary}"),
                if t.is_error() {
                    self.theme.error()
                } else {
                    self.theme.detail()
                },
            )));
        }
        if !t.output.is_empty() {
            detail_lines.push(Line::from(Span::styled(
                "─── output ───".to_string(),
                self.theme.muted(),
            )));
            for line in t.output.lines() {
                detail_lines.push(Line::from(Span::raw(line.to_string())));
            }
        }
        if t.loading_more {
            detail_lines.push(Line::from(Span::styled(
                "[loading more output…]",
                self.theme.warning(),
            )));
        } else if t.has_more_output {
            detail_lines.push(Line::from(Span::styled(
                format!(
                    "[loaded {} of {} — press 'm' to load more]",
                    format_tui_bytes(t.output.len() as u64),
                    format_tui_bytes(t.total_output_bytes)
                ),
                self.theme.warning(),
            )));
        } else if t.truncated_at_capture {
            let note = if t.total_output_bytes > t.output.len() as u64 {
                format!(
                    "[truncated at {} of {} (configured limit)]",
                    format_tui_bytes(t.output.len() as u64),
                    format_tui_bytes(t.total_output_bytes)
                )
            } else {
                "[output truncated (configured limit)]".to_string()
            };
            detail_lines.push(Line::from(Span::styled(note, self.theme.muted())));
        }

        let detail_height = usize::from(split[1].height.saturating_sub(2)).max(1);
        let max_scroll = detail_lines.len().saturating_sub(detail_height);
        let eff_scroll = detail_scroll.min(max_scroll);
        let visible_detail: Vec<Line<'static>> = detail_lines
            .into_iter()
            .skip(eff_scroll)
            .take(detail_height)
            .collect();
        let detail_title = if t.has_more_output {
            "Detail ([/] scroll · m load more)"
        } else {
            "Detail ([/] scroll)"
        };
        let detail_widget = Paragraph::new(visible_detail)
            .block(Block::default().borders(Borders::ALL).title(detail_title))
            .wrap(Wrap { trim: false });
        frame.render_widget(detail_widget, split[1]);
    }

    fn help_lines(&self, inner_width: usize) -> Vec<Line<'static>> {
        let compact = inner_width < 46;
        let heading =
            |title: &'static str| Line::from(Span::styled(title, self.theme.accent_bold()));
        let entry = |key: String, desc: String| {
            if compact {
                Line::from(vec![
                    Span::styled(format!(" {key}: "), self.theme.bold()),
                    Span::styled(desc, self.theme.detail()),
                ])
            } else {
                Line::from(vec![
                    Span::styled(format!("  {key:<16}"), self.theme.bold()),
                    Span::styled(desc, self.theme.detail()),
                ])
            }
        };

        let help_key = self.shortcuts.label(TuiShortcutAction::Help);
        let theme_value = if self.theme.mode().is_monochrome() {
            format!(
                "{} (monochrome forced by NO_COLOR/TERM)",
                self.theme.preset().as_str()
            )
        } else {
            self.theme.preset().as_str().to_string()
        };
        let movement_value = match self.preset {
            Preset::Standard => "standard (arrows / PgUp / PgDn)".to_string(),
            Preset::Vim => "vim (j/k, Ctrl+D/U, g/G)".to_string(),
            Preset::Emacs => "emacs (Ctrl+N/P, Ctrl+V/Alt+V, Alt+</>)".to_string(),
        };

        let mut lines = vec![
            heading("Core Controls"),
            entry("Enter".to_string(), "Send prompt / command".to_string()),
            entry("Alt+Enter".to_string(), "Insert newline".to_string()),
            entry("Esc".to_string(), "Cancel turn / close".to_string()),
            entry("Ctrl+C".to_string(), "Detach TUI".to_string()),
            entry(
                format!("{help_key} or /help"),
                "Toggle help overlay".to_string(),
            ),
            Line::from(""),
            heading("Navigation & Overlays"),
            entry(
                "Up/Down/PgUp/Dn".to_string(),
                "Scroll or move in lists".to_string(),
            ),
        ];

        for action in [
            TuiShortcutAction::Sessions,
            TuiShortcutAction::ModelMode,
            TuiShortcutAction::Handoff,
            TuiShortcutAction::ToolTree,
            TuiShortcutAction::Rewind,
            TuiShortcutAction::DiffReview,
            TuiShortcutAction::Queue,
            TuiShortcutAction::Trust,
            TuiShortcutAction::Settings,
        ] {
            lines.push(entry(
                self.shortcuts.label(action),
                action.label().to_string(),
            ));
        }

        lines.push(Line::from(""));
        lines.push(heading("Theme & Shortcuts"));
        lines.push(entry("Theme".to_string(), theme_value));
        lines.push(entry("Movement".to_string(), movement_value));
        for problem in self.shortcuts.problems() {
            lines.push(Line::from(Span::styled(
                format!("  [WARN] {problem}"),
                self.theme.warning(),
            )));
        }

        lines.extend([
            Line::from(""),
            heading("Permission Prompts"),
            entry(
                "Ctrl+E".to_string(),
                "Inspect full permission request".to_string(),
            ),
            entry(
                "Ctrl+Y / Ctrl+A".to_string(),
                "Allow once / allow for session".to_string(),
            ),
            entry(
                "Ctrl+X".to_string(),
                "Deny request (always available)".to_string(),
            ),
            entry(
                "Tab / Shift+Tab".to_string(),
                "Switch queued requests".to_string(),
            ),
            Line::from(""),
            heading("Slash Commands"),
            entry("/help".to_string(), "Open this help overlay".to_string()),
            entry(
                "/stop".to_string(),
                "Stop the turn and queued messages".to_string(),
            ),
            entry(
                "/retry".to_string(),
                "Send a failed message again".to_string(),
            ),
            entry(
                "/continue".to_string(),
                "Go on after a stopped response".to_string(),
            ),
            entry(
                "/handoff".to_string(),
                "Continue with another provider".to_string(),
            ),
            entry(
                "/reconnect".to_string(),
                "Restore a lost connection".to_string(),
            ),
            entry(
                "/login <claude|codex> [account] [device]".to_string(),
                "Sign in to Claude Code or Codex CLI".to_string(),
            ),
            entry(
                "/login cancel".to_string(),
                "Cancel an in-progress CLI sign-in".to_string(),
            ),
            entry(
                "/logout <claude|codex> [account]".to_string(),
                "Sign out of Claude Code or Codex CLI".to_string(),
            ),
            entry(
                "/account [name]".to_string(),
                "List, switch, add or remove CLI accounts".to_string(),
            ),
            entry(
                "/settings".to_string(),
                "Open settings (or /profile)".to_string(),
            ),
            entry(
                "/theme [name]".to_string(),
                "Show, set, or reset TUI theme".to_string(),
            ),
            entry(
                "/keys [reset]".to_string(),
                "Show or reset TUI shortcuts".to_string(),
            ),
            entry(
                "/side [msg]".to_string(),
                "Toggle or ask in side chat".to_string(),
            ),
            entry("/compact".to_string(), "Compact native context".to_string()),
            entry(
                "/pin <path>".to_string(),
                "Pin file (/pins, /unpin)".to_string(),
            ),
            entry(
                "/remember <txt>".to_string(),
                "Save memory (/memory)".to_string(),
            ),
            entry(
                "/mcp".to_string(),
                "List MCP servers (/plugins)".to_string(),
            ),
            entry("/skills".to_string(), "List skills".to_string()),
            entry(
                "/usage [days]".to_string(),
                "Show token & cost usage".to_string(),
            ),
        ]);
        lines
    }
}

/// Which tools of a failed turn may have changed something.
fn side_effect_text(failed: &FailedTurn) -> String {
    let tools = escape_untrusted(&failed.affected_tools.join(", "));
    if failed.ambiguous_tools {
        format!("These tools may have changed something, and not all finished: {tools}.")
    } else {
        format!("These tools may have changed something: {tools}.")
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn approval_action_line(base: &str, count: usize, inner_width: usize) -> String {
    const NEXT_HINT: &str = "  [Tab] Next";
    if count > 1 && base.len().saturating_add(NEXT_HINT.len()) <= inner_width {
        format!("{base}{NEXT_HINT}")
    } else {
        base.to_string()
    }
}

fn format_cooldown_badges(providers: &[ProviderHealthEntry]) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let mut seen: Vec<BackendKind> = Vec::new();
    let mut badges = Vec::new();
    for entry in providers {
        let label = match entry.status {
            ProviderHealthStatus::RateLimited {
                reset_at_unix: Some(until),
            } if until > now => {
                let rem = until - now;
                if rem >= 60 {
                    format!("{}: {}m{:02}s", entry.backend.as_str(), rem / 60, rem % 60)
                } else {
                    format!("{}: {rem}s", entry.backend.as_str())
                }
            }
            ProviderHealthStatus::RateLimited {
                reset_at_unix: Some(_),
            }
            | ProviderHealthStatus::Ready
            | ProviderHealthStatus::ExecutableFound { .. }
            | ProviderHealthStatus::Unavailable { .. } => continue,
            ProviderHealthStatus::RateLimited {
                reset_at_unix: None,
            } => format!("{}: limited", entry.backend.as_str()),
        };
        if !seen.contains(&entry.backend) {
            seen.push(entry.backend);
            badges.push(label);
        }
    }
    badges.join(" ")
}

fn checkpoint_label(checkpoint: &CheckpointSummary) -> String {
    let point = match checkpoint.kind {
        CheckpointKind::Turn => "before message",
        CheckpointKind::PreShell => "before command",
        CheckpointKind::Safety => "before rewind",
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    let minutes = now.saturating_sub(checkpoint.created_at).max(0) / 60;
    let age = match minutes {
        0 => "just now".to_string(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    };
    let uncovered = match checkpoint.skipped_files {
        0 => String::new(),
        n => format!(" [{n} file(s) not covered]"),
    };
    format!(
        "{age:>8}  {point}: {}{uncovered}",
        escape_untrusted(&checkpoint.summary)
    )
}

fn settings_context<'a>(
    session_id: &'a Option<String>,
    trust: &'a Option<TrustReview>,
    provider_health: &'a [ProviderHealthEntry],
) -> SettingsContext<'a> {
    SettingsContext {
        session_id: session_id.as_deref(),
        // The daemon reports the trust state after each replay.
        workspace_root: trust.as_ref().map(|review| review.workspace_root.as_str()),
        provider_health,
    }
}

fn modal_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    if area.width < 60 || area.height < 16 {
        area
    } else {
        centered_rect(percent_x, percent_y, area)
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

pub(crate) fn wrapped_line_count(lines: &[Line<'_>], max_width: u16) -> u16 {
    let width = usize::from(max_width.max(1));
    let mut total: usize = 0;

    for line in lines {
        let line_width = line.width();
        if line_width == 0 {
            total = total.saturating_add(1);
            continue;
        }
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let mut col: usize = 0;
        let mut row_count: usize = 1;

        for token in text.split_inclusive(char::is_whitespace) {
            let tok_len = Span::raw(token).width();
            if tok_len <= width {
                if col > 0 && col + tok_len > width {
                    row_count = row_count.saturating_add(1);
                    col = tok_len;
                } else {
                    col = col.saturating_add(tok_len);
                }
            } else {
                // Hard-wrap tokens longer than the viewport width.
                let mut remaining = tok_len;
                if col > 0 {
                    let take = width.saturating_sub(col);
                    remaining = remaining.saturating_sub(take);
                    if remaining > 0 {
                        row_count = row_count.saturating_add(1);
                    }
                }
                let extra_full = remaining / width;
                let rem = remaining % width;
                row_count = row_count.saturating_add(extra_full);
                if extra_full > 0 && rem == 0 {
                    row_count = row_count.saturating_sub(1);
                    col = width;
                } else {
                    col = rem;
                }
            }
        }
        total = total.saturating_add(row_count);
    }

    u16::try_from(total).unwrap_or(u16::MAX)
}

fn visible_window(total: usize, selected: usize, height: usize) -> std::ops::Range<usize> {
    let height = height.max(1);
    let clamped = selected.min(total.saturating_sub(1));
    let start = clamped.saturating_sub(height - 1);
    let end = start.saturating_add(height).min(total);
    start..end
}

fn format_session_row(marker: &str, sess: &SessionSummary, max_width: u16) -> String {
    let title = escape_untrusted(&sess.title);
    let suffix = format!(
        " ({}, {:?})",
        sess.active_backend.as_str(),
        sess.autonomy_mode
    );
    let full = format!("{marker}{title}{suffix}");
    let limit = usize::from(max_width.max(1));
    if Span::raw(full.as_str()).width() <= limit {
        return full;
    }
    let fixed_width = Span::raw(marker)
        .width()
        .saturating_add(Span::raw(suffix.as_str()).width());
    let title_budget = limit.saturating_sub(fixed_width);
    if title_budget >= 8 {
        let trimmed_title =
            truncate_single_line(&title, u16::try_from(title_budget).unwrap_or(u16::MAX));
        return format!("{marker}{trimmed_title}{suffix}");
    }
    truncate_single_line(&full, max_width)
}

fn append_bounded_tui(buf: &mut String, chunk: &str, max_bytes: usize) {
    if buf.len().saturating_add(chunk.len()) <= max_bytes {
        buf.push_str(chunk);
        return;
    }
    let remaining = max_bytes.saturating_sub(buf.len());
    if remaining == 0 {
        return;
    }
    let mut end = remaining;
    while end > 0 && !chunk.is_char_boundary(end) {
        end -= 1;
    }
    buf.push_str(&chunk[..end]);
}

fn truncate_single_line(s: &str, max_width: u16) -> String {
    let limit = usize::from(max_width.max(1));
    let first = s.lines().next().unwrap_or("");
    if Span::raw(first).width() <= limit {
        return first.to_string();
    }
    let ellipsis = if limit > 3 { "..." } else { "" };
    let target = limit.saturating_sub(ellipsis.len());
    let mut out = String::new();
    let mut used = 0usize;
    let mut buf = [0u8; 4];
    for ch in first.chars() {
        let ch_str: &str = ch.encode_utf8(&mut buf);
        let w = Span::raw(ch_str).width();
        if used.saturating_add(w) > target {
            break;
        }
        out.push(ch);
        used = used.saturating_add(w);
    }
    out.push_str(ellipsis);
    out
}

fn format_approx_tokens(tokens: u64) -> String {
    if tokens >= 1_000 {
        format!("{}k", (tokens.saturating_add(500)) / 1_000)
    } else {
        tokens.to_string()
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_000 {
        let tenths = bytes.saturating_add(50) / 100;
        format!("{}.{}k", tenths / 10, tenths % 10)
    } else {
        format!("{bytes}B")
    }
}

fn format_context_attached(items: &[AttachedItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut attached = Vec::new();
    let mut failed = Vec::new();
    for item in items {
        let label = escape_untrusted(&item.label);
        if let Some(err) = &item.error {
            failed.push(format!("{label} ({})", escape_untrusted(err)));
        } else {
            let size = format_bytes(item.bytes);
            if item.truncated {
                attached.push(format!("{label} ({size}, cut)"));
            } else {
                attached.push(format!("{label} ({size})"));
            }
        }
    }
    match (attached.is_empty(), failed.is_empty()) {
        (false, false) => Some(format!(
            "attached: {} · failed: {}",
            attached.join(", "),
            failed.join(", ")
        )),
        (false, true) => Some(format!("attached: {}", attached.join(", "))),
        (true, false) => Some(format!("failed: {}", failed.join(", "))),
        (true, true) => None,
    }
}

fn extension_scope_str(scope: ExtensionScope) -> &'static str {
    match scope {
        ExtensionScope::Global => "global",
        ExtensionScope::Plugin => "plugin",
        ExtensionScope::Project => "project",
    }
}

fn mcp_state_str(state: McpServerState) -> &'static str {
    match state {
        McpServerState::Stopped => "stopped",
        McpServerState::Starting => "starting",
        McpServerState::Ready => "ready",
        McpServerState::Failed => "failed",
        McpServerState::Untrusted => "untrusted",
        McpServerState::Disabled => "disabled",
    }
}

fn skill_state_str(state: SkillState) -> &'static str {
    match state {
        SkillState::Active => "active",
        SkillState::Disabled => "disabled",
        SkillState::Shadowed => "shadowed",
        SkillState::Untrusted => "untrusted",
        SkillState::Invalid => "invalid",
    }
}

fn format_mcp_servers(servers: &[McpServerInfo]) -> String {
    if servers.is_empty() {
        return "no MCP servers configured".to_string();
    }
    let mut lines = vec![format!("mcp servers ({}):", servers.len())];
    for srv in servers {
        let mut line = format!(
            "  {}  [{}, {}]  {}",
            escape_untrusted(&srv.name),
            extension_scope_str(srv.scope),
            mcp_state_str(srv.state),
            escape_untrusted(&srv.target),
        );
        if !srv.tools.is_empty() {
            let noun = if srv.tools.len() == 1 {
                "tool"
            } else {
                "tools"
            };
            line.push_str(&format!("  ({} {noun})", srv.tools.len()));
        }
        if !srv.variables.is_empty() {
            let vars: Vec<String> = srv.variables.iter().map(|v| escape_untrusted(v)).collect();
            line.push_str(&format!("  vars: {}", vars.join(", ")));
        }
        if let Some(detail) = &srv.detail {
            line.push_str(&format!("  — {}", escape_untrusted(detail)));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn format_plugins(plugins: &[PluginInfo]) -> String {
    if plugins.is_empty() {
        return "no plugins installed".to_string();
    }
    let mut lines = vec![format!("plugins ({}):", plugins.len())];
    for plugin in plugins {
        let state = if plugin.error.is_some() {
            "invalid"
        } else if plugin.enabled {
            "enabled"
        } else {
            "disabled"
        };
        let mut line = format!(
            "  {}  ({})  [{state}]",
            escape_untrusted(&plugin.id),
            escape_untrusted(&plugin.name),
        );
        if !plugin.mentions.is_empty() {
            let mentions: Vec<String> = plugin
                .mentions
                .iter()
                .map(|m| escape_untrusted(m))
                .collect();
            line.push_str(&format!("  mentions: {}", mentions.join(", ")));
        }
        if let Some(err) = &plugin.error {
            line.push_str(&format!("  — {}", escape_untrusted(err)));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn format_skills(skills: &[SkillInfo]) -> String {
    if skills.is_empty() {
        return "no skills found".to_string();
    }
    let mut lines = vec![format!("skills ({}):", skills.len())];
    for skill in skills {
        let mut line = format!(
            "  {}  [{}, {}]  {}",
            escape_untrusted(&skill.name),
            extension_scope_str(skill.scope),
            skill_state_str(skill.state),
            format_bytes(skill.bytes),
        );
        if !skill.description.is_empty() {
            line.push_str(&format!("  {}", escape_untrusted(&skill.description)));
        }
        if let Some(detail) = &skill.detail {
            line.push_str(&format!("  — {}", escape_untrusted(detail)));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn format_extension_list(
    section: Option<ExtensionSection>,
    servers: &[McpServerInfo],
    plugins: &[PluginInfo],
    skills: &[SkillInfo],
) -> String {
    match section {
        Some(ExtensionSection::Servers) => format_mcp_servers(servers),
        Some(ExtensionSection::Plugins) => format_plugins(plugins),
        Some(ExtensionSection::Skills) => format_skills(skills),
        None => [
            format_mcp_servers(servers),
            format_plugins(plugins),
            format_skills(skills),
        ]
        .join("\n"),
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn format_pins(pins: &[PinnedItem]) -> String {
    if pins.is_empty() {
        return "no pinned context".to_string();
    }
    let mut lines = vec![format!("pinned context ({}):", pins.len())];
    for pin in pins {
        let id = short_id(&pin.id);
        match &pin.source {
            PinSource::File { path } => {
                lines.push(format!("  {id}  file  {}", escape_untrusted(path)));
            }
            PinSource::Text { content } => {
                lines.push(format!("  {id}  text  {}", escape_untrusted(content)));
            }
        }
    }
    lines.join("\n")
}

fn memory_scope_str(scope: MemoryScope) -> &'static str {
    match scope {
        MemoryScope::Global => "global",
        MemoryScope::Workspace => "workspace",
    }
}

fn memory_provenance_str(provenance: MemoryProvenance) -> &'static str {
    match provenance {
        MemoryProvenance::User => "user",
        MemoryProvenance::VerifiedTurn => "verified_turn",
        MemoryProvenance::ExternalTainted => "external_tainted",
    }
}

fn format_memory_line(entry: &MemoryEntry) -> String {
    let approval = if entry.approved {
        ""
    } else {
        ", needs approval"
    };
    format!(
        "  {}  [{}, {}{approval}]  {}",
        short_id(&entry.id),
        memory_scope_str(entry.scope),
        memory_provenance_str(entry.provenance),
        escape_untrusted(&entry.content),
    )
}

fn format_memory_list(memories: &[MemoryEntry]) -> String {
    if memories.is_empty() {
        return "no memories found".to_string();
    }
    let mut lines = vec![format!("memories ({}):", memories.len())];
    for entry in memories {
        lines.push(format_memory_line(entry));
    }
    lines.join("\n")
}

fn format_memory_changed(change: MemoryChange, memory: &MemoryEntry) -> String {
    let verb = match change {
        MemoryChange::Saved => "saved",
        MemoryChange::Approved => "approved",
        MemoryChange::Deleted => "deleted",
    };
    let approval = if memory.approved {
        ""
    } else {
        ", needs approval"
    };
    format!(
        "memory {verb}: {} [{}, {}{approval}] {}",
        short_id(&memory.id),
        memory_scope_str(memory.scope),
        memory_provenance_str(memory.provenance),
        escape_untrusted(&memory.content),
    )
}

fn format_opt_tokens(value: Option<u64>, incomplete: bool) -> String {
    match value {
        None => "-".to_string(),
        Some(n) if incomplete => format!("{n}+"),
        Some(n) => n.to_string(),
    }
}

fn format_opt_cost(cost_micros: Option<u64>, incomplete: bool) -> String {
    match cost_micros {
        None => "-".to_string(),
        Some(micros) => {
            let dollars = micros / 1_000_000;
            let frac = (micros % 1_000_000) / 100;
            let suffix = if incomplete { "+" } else { "" };
            format!("${dollars}.{frac:04}{suffix}")
        }
    }
}

fn format_usage_report(days: u32, rows: &[UsageRow]) -> String {
    if rows.is_empty() {
        return format!("no usage recorded in the last {days} day(s)");
    }
    let mut lines = vec![
        format!("usage (last {days} day(s)):"),
        "  backend  model  turns  input  cached  output  cost".to_string(),
    ];
    for row in rows {
        let incomplete = row.has_gaps;
        let model = row
            .model
            .as_deref()
            .map(escape_untrusted)
            .unwrap_or_else(|| "-".to_string());
        lines.push(format!(
            "  {}  {}  {}  {}  {}  {}  {}",
            row.backend.as_str(),
            model,
            row.turns,
            format_opt_tokens(row.input_tokens, incomplete),
            format_opt_tokens(row.cached_tokens, incomplete),
            format_opt_tokens(row.output_tokens, incomplete),
            format_opt_cost(row.cost_micros, incomplete),
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use zeal_protocol::{ProjectConfigFile, ServerEvent};

    fn render_to_string(app: &TuiApp, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("create test terminal");
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw frame");

        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn tui_app_renders_streamed_echo_events() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, None);
        let sid = "sess-1234".to_string();

        let events = vec![
            EventEnvelope {
                session_id: sid.clone(),
                seq: 1,
                event: ServerEvent::SessionCreated {
                    session_id: sid.clone(),
                    title: "Test Session".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 2,
                event: ServerEvent::UserMessage {
                    content: "hi".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 3,
                event: ServerEvent::AgentStateChanged {
                    state: "streaming".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 4,
                event: ServerEvent::TokenDelta {
                    text: "echo: ".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 5,
                event: ServerEvent::TokenDelta {
                    text: "hi".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 6,
                event: ServerEvent::TurnCompleted,
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 7,
                event: ServerEvent::AgentStateChanged {
                    state: "idle".to_string(),
                },
            },
        ];

        for env in events {
            app.apply_event(env);
        }

        let rendered = render_to_string(&app, 80, 24);
        assert!(
            rendered.contains("echo: hi"),
            "rendered buffer missing streamed echo reply:\n{rendered}"
        );
        assert!(
            rendered.contains("hi"),
            "rendered buffer missing user message:\n{rendered}"
        );
        assert!(
            rendered.contains("daemon"),
            "rendered buffer missing connection mode:\n{rendered}"
        );
        assert!(
            rendered.contains(&sid),
            "rendered buffer missing session ID:\n{rendered}"
        );
        assert!(
            rendered.contains("idle"),
            "rendered buffer missing agent state:\n{rendered}"
        );
    }

    #[test]
    fn tui_app_input_editing_and_in_process_mode() {
        let mut app = TuiApp::new(ConnectionMode::InProcess, Some("local-1".to_string()));
        for c in "helx".chars() {
            app.handle_input_char(c);
        }
        app.handle_backspace();
        app.handle_input_char('l');
        app.handle_input_char('o');

        let rendered = render_to_string(&app, 80, 24);
        assert!(rendered.contains("in-process"));
        assert!(rendered.contains("local-1"));
        assert!(rendered.contains("> hello"));

        assert_eq!(app.take_input(), "hello");
        assert_eq!(app.take_input(), "");
    }

    #[test]
    fn tool_activity_tree_auto_folds_on_assistant_text_and_toggles() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::ToolCallStarted {
                call_id: "c1".to_string(),
                tool_name: "Bash".to_string(),
                input_summary: "cargo test".to_string(),
                target: Some("cargo test".to_string()),
                detail: None,
            },
        });
        let running = render_to_string(&app, 80, 24);
        assert!(
            running.contains("Running cargo test"),
            "expected live operation summary while running:\n{running}"
        );
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 2,
            event: ServerEvent::ToolCallCompleted {
                call_id: "c1".to_string(),
                is_error: false,
                summary: "ok".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Completed),
                duration_ms: Some(120),
                output_preview: None,
                total_output_bytes: None,
                truncated: false,
                has_more_output: false,
            },
        });

        let collapsed = render_to_string(&app, 80, 24);
        assert!(
            collapsed.contains("Ran 1 command") && collapsed.contains("120ms"),
            "expected calm collapsed summary with duration:\n{collapsed}"
        );

        app.toggle_tool_tree();
        let expanded = render_to_string(&app, 80, 24);
        assert!(
            expanded.contains("Bash") && expanded.contains("cargo test"),
            "expected expanded tool row after toggle:\n{expanded}"
        );

        app.toggle_tool_tree();
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 3,
            event: ServerEvent::TokenDelta {
                text: "Done.".to_string(),
            },
        });
        let folded = render_to_string(&app, 80, 24);
        assert!(
            folded.contains("Ran 1 command"),
            "expected collapsed summary row after assistant text:\n{folded}"
        );
        assert!(
            !folded.contains("cargo test"),
            "detailed row should be hidden when folded:\n{folded}"
        );

        app.toggle_tool_tree();
        let reopened = render_to_string(&app, 80, 24);
        assert!(
            reopened.contains("cargo test"),
            "detailed row should reappear after toggle:\n{reopened}"
        );
    }

    #[test]
    fn inline_permission_card_renders_and_clears_on_resolution() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-1".to_string(),
                session_id: "s1".to_string(),
                tool_name: "Bash".to_string(),
                summary: "Run cargo test".to_string(),
                detail: "{\"command\":\"cargo test\"}".to_string(),
                details: None,
            },
        });

        let with_card = render_to_string(&app, 80, 24);
        assert!(app.pending_approval().is_some());
        assert!(with_card.contains("Bash"), "{with_card}");
        assert!(with_card.contains("Run cargo test"), "{with_card}");
        assert!(
            with_card.contains("[Ctrl+Y] Allow once")
                && with_card.contains("[Ctrl+A] Allow session")
                && with_card.contains("[Ctrl+X] Deny"),
            "missing approval hints:\n{with_card}"
        );

        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 2,
            event: ServerEvent::PermissionResolved {
                request_id: "req-1".to_string(),
                decision: zeal_protocol::PermissionDecision::AllowOnce,
                decided_by: "user".to_string(),
            },
        });

        let cleared = render_to_string(&app, 80, 24);
        assert!(app.pending_approval().is_none());
        assert!(!cleared.contains("[y] Allow once"), "{cleared}");
    }

    #[test]
    fn scroll_offset_clamps_to_wrapped_height_and_recovers_on_single_scroll_down() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let long_text = (0..40)
            .map(|i| format!("Line {i:02}: {}", "abcdefghij".repeat(6)))
            .collect::<Vec<_>>()
            .join("\n");
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::TokenDelta { text: long_text },
        });

        let bottom = render_to_string(&app, 80, 24);
        assert!(
            bottom.contains("Line 39"),
            "expected bottom line:\n{bottom}"
        );

        app.scroll_up_by(500);
        let top = render_to_string(&app, 80, 24);
        assert!(
            top.contains("Line 00"),
            "expected top line after large scroll:\n{top}"
        );

        app.scroll_down_by(1);
        let moved = render_to_string(&app, 80, 24);
        assert_ne!(
            top, moved,
            "single scroll_down_by(1) must move viewport immediately after clamping"
        );
    }

    #[test]
    fn sessions_and_model_mode_modals_render_and_navigate() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::SessionList {
                sessions: vec![
                    zeal_protocol::SessionSummary {
                        account: None,
                        session_id: "s1".to_string(),
                        title: "First".to_string(),
                        workspace_root: ".".to_string(),
                        autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
                        active_backend: zeal_protocol::BackendKind::Claude,
                        model: Some("sonnet".to_string()),
                        acp_agent: None,
                        reasoning_effort: None,
                        pinned: false,
                        archived: false,
                        last_message_at: 1,
                        created_at: 1,
                        activity: zeal_protocol::SessionActivity::default(),
                    },
                    zeal_protocol::SessionSummary {
                        account: None,
                        session_id: "s2".to_string(),
                        title: "Second".to_string(),
                        workspace_root: ".".to_string(),
                        autonomy_mode: zeal_protocol::AutonomyMode::Plan,
                        active_backend: zeal_protocol::BackendKind::Echo,
                        model: None,
                        acp_agent: None,
                        reasoning_effort: None,
                        pinned: false,
                        archived: false,
                        last_message_at: 2,
                        created_at: 2,
                        activity: zeal_protocol::SessionActivity::default(),
                    },
                ],
            },
        });

        app.open_sessions_modal();
        assert!(matches!(
            app.active_modal(),
            ActiveModal::Sessions { selected: 0 }
        ));
        app.modal_move_down();
        assert!(matches!(
            app.active_modal(),
            ActiveModal::Sessions { selected: 1 }
        ));
        let sessions_view = render_to_string(&app, 80, 24);
        assert!(sessions_view.contains("Sessions"), "{sessions_view}");
        assert!(sessions_view.contains("First") && sessions_view.contains("Second"));

        app.open_model_mode_modal();
        assert!(matches!(
            app.active_modal(),
            ActiveModal::ModelMode { selected: 0 }
        ));
        let mode_view = render_to_string(&app, 80, 24);
        assert!(mode_view.contains("Mode / Backend"), "{mode_view}");
        assert!(mode_view.contains("Plan") && mode_view.contains("Supervised"));

        app.close_modal();
        assert!(matches!(app.active_modal(), ActiveModal::None));
    }

    #[test]
    fn ignores_events_from_other_sessions_after_switch() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("sess-b".to_string()));
        app.apply_event(EventEnvelope {
            session_id: "sess-a".to_string(),
            seq: 1,
            event: ServerEvent::TokenDelta {
                text: "LEAK_FROM_A".to_string(),
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "sess-a".to_string(),
            seq: 2,
            event: ServerEvent::PermissionRequested {
                request_id: "req-a".to_string(),
                session_id: "sess-a".to_string(),
                tool_name: "Bash".to_string(),
                summary: "EVIL_A".to_string(),
                detail: "{}".to_string(),
                details: None,
            },
        });

        let rendered = render_to_string(&app, 80, 24);
        assert!(!rendered.contains("LEAK_FROM_A"), "{rendered}");
        assert!(app.pending_approval().is_none());

        app.reset_for_session(None);
        app.apply_event(EventEnvelope {
            session_id: "sess-a".to_string(),
            seq: 3,
            event: ServerEvent::TokenDelta {
                text: "HIJACK".to_string(),
            },
        });
        assert_eq!(app.session_id(), None);
    }

    #[test]
    fn tui_model_mode_modal_switches_between_claude_codex_native_and_renders_rate_limit() {
        use crate::{UiAction, handle_terminal_event};
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        assert!(MODEL_MODE_OPTIONS.contains(&ModelModeOption::SetBackend(BackendKind::Claude)));
        assert!(MODEL_MODE_OPTIONS.contains(&ModelModeOption::SetBackend(BackendKind::Codex)));
        assert!(MODEL_MODE_OPTIONS.contains(&ModelModeOption::SetBackend(BackendKind::Native)));
        assert!(MODEL_MODE_OPTIONS.contains(&ModelModeOption::SetBackend(BackendKind::Echo)));

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let native_idx = MODEL_MODE_OPTIONS
            .iter()
            .position(|opt| *opt == ModelModeOption::SetBackend(BackendKind::Native))
            .expect("native option");

        app.open_model_mode_modal();
        for _ in 0..native_idx {
            app.modal_move_down();
        }
        let action = handle_terminal_event(
            &mut app,
            crossterm::event::Event::Key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )),
        );
        assert_eq!(
            action,
            UiAction::SendCommand(zeal_protocol::ClientCommand::SetSessionBackend {
                session_id: "s1".to_string(),
                backend: BackendKind::Native,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            })
        );

        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 10,
            event: ServerEvent::RateLimitHit {
                backend: BackendKind::Codex,
                reset_at_unix: Some(1_760_000_000),
                message: "quota hit".to_string(),
            },
        });
        let rendered = render_to_string(&app, 120, 24);
        assert!(
            rendered.contains("rate limit (codex): quota hit"),
            "transcript missing rate limit notice:\n{rendered}"
        );
        let first_line = rendered.lines().next().unwrap_or("");
        assert!(
            first_line.contains("LIMIT"),
            "status bar missing rate limit notice:\n{first_line}"
        );
    }

    fn live(event: ServerEvent) -> EventEnvelope {
        EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event,
        }
    }

    /// A reply sent to this client only.
    fn direct(event: ServerEvent) -> EventEnvelope {
        EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event,
        }
    }

    fn trust_status(state: WorkspaceTrustState, content: &str) -> ServerEvent {
        ServerEvent::WorkspaceTrustStatus {
            workspace_root: "/repo".to_string(),
            state,
            bundle_sha256: Some("ab".repeat(32)),
            files: vec![ProjectConfigFile {
                path: ".zeal/hooks.toml".to_string(),
                content: content.to_string(),
            }],
            notices: Vec::new(),
        }
    }

    fn attached_app() -> TuiApp {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(live(ServerEvent::ReplayComplete {
            session_id: "s1".to_string(),
            last_seq: 1,
        }));
        let query = ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Session {
                session_id: "s1".to_string(),
            },
        };
        assert_eq!(app.take_commands(), [query]);
        app
    }

    #[test]
    fn untrusted_config_opens_a_review_that_can_be_granted_once_read() {
        let mut app = attached_app();
        let long = format!("{}last = 1", "x = 1\n".repeat(100));
        app.apply_event(direct(trust_status(WorkspaceTrustState::Untrusted, &long)));
        assert_eq!(app.active_modal(), &ActiveModal::Trust { scroll: 0 });
        let rendered = render_to_string(&app, 100, 30);
        assert!(rendered.contains(".zeal/hooks.toml"), "{rendered}");
        assert!(rendered.contains("READ-ONLY"), "{rendered}");
        assert_eq!(app.grant_command(), None, "the end was not shown yet");

        for _ in 0..200 {
            app.modal_move_down();
        }
        assert!(render_to_string(&app, 100, 30).contains("last = 1"));
        assert_eq!(
            app.grant_command(),
            Some(ClientCommand::TrustWorkspace {
                workspace: WorkspaceRef::Session {
                    session_id: "s1".to_string()
                },
                bundle_sha256: "ab".repeat(32),
            })
        );

        app.apply_event(direct(trust_status(WorkspaceTrustState::Trusted, &long)));
        assert_eq!(app.active_modal(), &ActiveModal::None);
        assert!(!render_to_string(&app, 100, 30).contains("READ-ONLY"));
    }

    #[test]
    fn dismissed_review_reopens_only_for_other_content_or_on_request() {
        let mut app = attached_app();
        let status = |content: &str| direct(trust_status(WorkspaceTrustState::Untrusted, content));
        app.apply_event(status("a = 1"));
        app.dismiss_trust_review();
        app.apply_event(status("a = 1"));
        assert_eq!(app.active_modal(), &ActiveModal::None);

        app.request_trust_review();
        app.apply_event(status("a = 1"));
        assert_eq!(app.active_modal(), &ActiveModal::Trust { scroll: 0 });
        app.dismiss_trust_review();

        app.apply_event(status("a = 2"));
        assert_eq!(app.active_modal(), &ActiveModal::Trust { scroll: 0 });
        render_to_string(&app, 100, 30);
        assert!(app.grant_command().is_some());
        app.apply_event(status("a = 3"));
        assert_eq!(app.grant_command(), None, "new content was not shown yet");
    }

    #[test]
    fn only_live_restricted_turns_query_trust() {
        let restricted = || {
            live(ServerEvent::WorkspaceTrustStatus {
                workspace_root: "/repo".to_string(),
                state: WorkspaceTrustState::Changed,
                bundle_sha256: None,
                files: Vec::new(),
                notices: Vec::new(),
            })
        };
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(restricted());
        assert!(app.take_commands().is_empty());

        let mut app = attached_app();
        app.apply_event(restricted());
        assert_eq!(app.take_commands().len(), 1);
    }

    fn checkpoint(id: &str, kind: CheckpointKind, summary: &str) -> CheckpointSummary {
        CheckpointSummary {
            checkpoint_id: id.to_string(),
            kind,
            summary: summary.to_string(),
            created_at: 0,
            skipped_files: 0,
        }
    }

    #[test]
    fn rewind_needs_a_choice_and_a_confirmation() {
        let mut app = attached_app();
        app.open_rewind_modal();
        assert_eq!(
            app.take_commands(),
            [ClientCommand::ListCheckpoints {
                session_id: "s1".to_string()
            }]
        );
        assert_eq!(app.accept_rewind(), None, "the list has not arrived");
        app.apply_event(direct(ServerEvent::CheckpointList {
            session_id: "s1".to_string(),
            checkpoints: vec![
                checkpoint("c2", CheckpointKind::PreShell, "cargo test"),
                checkpoint("c1", CheckpointKind::Turn, "fix the bug"),
            ],
        }));
        app.modal_move_down();
        app.modal_move_down();
        let rendered = render_to_string(&app, 120, 24);
        assert!(
            rendered.contains("before command: cargo test"),
            "{rendered}"
        );
        assert!(rendered.contains("▶"), "{rendered}");

        assert_eq!(app.accept_rewind(), None);
        app.back_from_rewind();
        assert_eq!(app.accept_rewind(), None, "Esc withdrew the first Enter");
        assert_eq!(
            app.accept_rewind(),
            Some(ClientCommand::RestoreCheckpoint {
                session_id: "s1".to_string(),
                checkpoint_id: "c1".to_string(),
            })
        );
        assert_eq!(app.active_modal(), &ActiveModal::None);
    }

    #[test]
    fn a_live_rewind_reloads_the_transcript_once() {
        let mut app = attached_app();
        let restored = || {
            live(ServerEvent::CheckpointRestored {
                checkpoint_id: "c1".to_string(),
                safety_checkpoint_id: "c9".to_string(),
                restored_files: 2,
                deleted_files: 1,
                skipped: vec!["big.bin".to_string()],
            })
        };
        app.apply_event(live(ServerEvent::UserMessage {
            content: "undone message".to_string(),
        }));
        app.apply_event(restored());
        assert_eq!(
            app.take_commands(),
            [ClientCommand::ResyncSession {
                session_id: "s1".to_string()
            }]
        );

        // The replay starts with `SessionCreated` and ends with the rewind itself.
        app.apply_event(live(ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "t".to_string(),
        }));
        // The turn's start precedes its checkpoint; its end was rewound.
        app.apply_event(live(ServerEvent::AgentStateChanged {
            state: "streaming".to_string(),
        }));
        app.apply_event(restored());
        assert_eq!(app.agent_state(), "idle");
        assert!(app.take_commands().is_empty(), "no endless reload");
        let rendered = render_to_string(&app, 100, 24);
        assert!(!rendered.contains("undone message"), "{rendered}");
        assert!(rendered.contains("2 file(s) restored"), "{rendered}");
        assert!(rendered.contains("big.bin"), "{rendered}");
    }

    #[test]
    fn tui_renders_handoff_banner_and_provider_cooldown_badge() {
        let mut app = attached_app();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_secs() as i64;
        app.apply_event(live(ServerEvent::SessionUpdated {
            account: None,
            session_id: "s1".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Codex,
            model: Some("o4-mini".to_string()),
            acp_agent: None,
            reasoning_effort: None,
        }));
        app.apply_event(live(ServerEvent::HandoffCreated {
            handoff_id: "ho-1".to_string(),
            session_id: "s1".to_string(),
            from_backend: BackendKind::Claude,
            to_backend: BackendKind::Codex,
            reason: "rate limit".to_string(),
            summary_md: "## Handoff".to_string(),
        }));
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::ProviderHealthUpdated {
                providers: vec![zeal_protocol::ProviderHealthEntry {
                    backend: BackendKind::Claude,
                    acp_agent: None,
                    llm_provider: None,
                    detail: None,
                    status: zeal_protocol::ProviderHealthStatus::RateLimited {
                        reset_at_unix: Some(now + 250),
                    },
                    sign_in: None,
                    cli_version: None,
                    sign_in_checking: false,
                    setup: None,
                    accounts: Vec::new(),
                    named_accounts: Vec::new(),
                    last_checked_at: now,
                }],
            },
        });

        let rendered = render_to_string(&app, 120, 24);
        assert!(
            rendered.contains("Handoff: claude -> codex (rate limit)"),
            "missing handoff banner:\n{rendered}"
        );
        assert!(
            rendered.contains("codex/o4-mini"),
            "HandoffCreated must preserve model set by SessionUpdated:\n{rendered}"
        );
        assert!(
            rendered.contains("claude: 4m"),
            "missing live rate-limit cooldown badge:\n{rendered}"
        );
    }

    #[test]
    fn usage_report_shows_unknown_as_dash() {
        let mut app = attached_app();
        app.apply_event(direct(ServerEvent::UsageReport {
            days: 30,
            rows: vec![
                zeal_protocol::UsageRow {
                    backend: BackendKind::Echo,
                    provider: None,
                    model: None,
                    turns: 1,
                    incomplete_turns: 1,
                    has_gaps: true,
                    input_tokens: None,
                    cached_tokens: None,
                    output_tokens: None,
                    cost_micros: None,
                },
                zeal_protocol::UsageRow {
                    backend: BackendKind::Native,
                    provider: Some("anthropic".to_string()),
                    model: Some("claude-sonnet".to_string()),
                    turns: 3,
                    incomplete_turns: 1,
                    has_gaps: true,
                    input_tokens: Some(1200),
                    cached_tokens: Some(300),
                    output_tokens: Some(400),
                    cost_micros: Some(15_000),
                },
            ],
        }));

        let rendered = render_to_string(&app, 120, 24);
        let echo_line = rendered
            .lines()
            .find(|line| line.contains("echo"))
            .expect("echo usage row");
        assert!(echo_line.contains('-'), "{echo_line}");
        assert!(
            !echo_line.contains('0'),
            "row of turn without reports must not contain 0: {echo_line}"
        );

        let native_line = rendered
            .lines()
            .find(|line| line.contains("claude-sonnet"))
            .expect("native usage row");
        assert!(native_line.contains("1200+"), "{native_line}");
        assert!(native_line.contains("300+"), "{native_line}");
        assert!(native_line.contains("400+"), "{native_line}");
    }

    #[test]
    fn memory_list_marks_entries_that_need_approval() {
        let mut app = attached_app();
        app.apply_event(direct(ServerEvent::MemoryList {
            memories: vec![
                zeal_protocol::MemoryEntry {
                    id: "aaaa1111bbbb2222".to_string(),
                    scope: zeal_protocol::MemoryScope::Workspace,
                    content: "build with -j 2".to_string(),
                    provenance: zeal_protocol::MemoryProvenance::ExternalTainted,
                    approved: false,
                    source_session_id: Some("s1".to_string()),
                    updated_at: 100,
                },
                zeal_protocol::MemoryEntry {
                    id: "cccc3333dddd4444".to_string(),
                    scope: zeal_protocol::MemoryScope::Global,
                    content: "prefer pure rust".to_string(),
                    provenance: zeal_protocol::MemoryProvenance::User,
                    approved: true,
                    source_session_id: None,
                    updated_at: 200,
                },
            ],
        }));

        let rendered = render_to_string(&app, 120, 24);
        let tainted_line = rendered
            .lines()
            .find(|line| line.contains("build with -j 2"))
            .expect("tainted memory row");
        assert!(tainted_line.contains("aaaa1111"), "{tainted_line}");
        assert!(!tainted_line.contains("bbbb2222"), "{tainted_line}");
        assert!(tainted_line.contains("workspace"), "{tainted_line}");
        assert!(tainted_line.contains("needs approval"), "{tainted_line}");

        let user_line = rendered
            .lines()
            .find(|line| line.contains("prefer pure rust"))
            .expect("user memory row");
        assert!(user_line.contains("cccc3333"), "{user_line}");
        assert!(user_line.contains("global"), "{user_line}");
        assert!(!user_line.contains("needs approval"), "{user_line}");
    }

    #[test]
    fn compaction_events_are_reported_in_one_line() {
        let mut app = attached_app();
        app.apply_event(live(ServerEvent::ContextCompacted {
            summary: "SECRET_SUMMARY_BODY_NOT_SHOWN".to_string(),
            through_seq: 10,
            tokens_before: 150_000,
            tokens_after: 40_000,
            automatic: true,
        }));
        app.apply_event(live(ServerEvent::ContextCompactionFailed {
            reason: "provider timed out".to_string(),
        }));
        let count_before_taint = app.items.len();
        app.apply_event(live(ServerEvent::ContextTainted {
            source: "run_shell".to_string(),
        }));
        assert_eq!(
            app.items.len(),
            count_before_taint,
            "ContextTainted must not add any transcript item"
        );

        let rendered = render_to_string(&app, 120, 24);
        assert!(
            rendered.contains("context compacted: about 150k -> 40k tokens"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("SECRET_SUMMARY_BODY_NOT_SHOWN"),
            "summary text must not be shown:\n{rendered}"
        );
        assert!(
            rendered.contains("context not compacted: provider timed out"),
            "{rendered}"
        );
    }

    #[test]
    fn pinned_context_and_memory_changed_render_and_ignore_other_sessions() {
        let mut app = attached_app();
        app.apply_event(direct(ServerEvent::PinnedContext {
            session_id: "other-session".to_string(),
            pins: vec![zeal_protocol::PinnedItem {
                id: "9999888877776666".to_string(),
                source: zeal_protocol::PinSource::File {
                    path: "LEAKED.md".to_string(),
                },
            }],
        }));
        app.apply_event(direct(ServerEvent::PinnedContext {
            session_id: "s1".to_string(),
            pins: vec![
                zeal_protocol::PinnedItem {
                    id: "1111222233334444".to_string(),
                    source: zeal_protocol::PinSource::File {
                        path: "Cargo.toml".to_string(),
                    },
                },
                zeal_protocol::PinnedItem {
                    id: "5555666677778888".to_string(),
                    source: zeal_protocol::PinSource::Text {
                        content: "keep tests fast".to_string(),
                    },
                },
            ],
        }));
        app.apply_event(direct(ServerEvent::MemoryChanged {
            change: zeal_protocol::MemoryChange::Approved,
            memory: zeal_protocol::MemoryEntry {
                id: "deadbeefcafebabe".to_string(),
                scope: zeal_protocol::MemoryScope::Workspace,
                content: "approved fact".to_string(),
                provenance: zeal_protocol::MemoryProvenance::ExternalTainted,
                approved: true,
                source_session_id: Some("s1".to_string()),
                updated_at: 300,
            },
        }));

        let rendered = render_to_string(&app, 120, 24);
        assert!(!rendered.contains("LEAKED.md"), "{rendered}");
        assert!(rendered.contains("11112222"), "{rendered}");
        assert!(rendered.contains("Cargo.toml"), "{rendered}");
        assert!(rendered.contains("55556666"), "{rendered}");
        assert!(rendered.contains("keep tests fast"), "{rendered}");
        assert!(rendered.contains("deadbeef"), "{rendered}");
        assert!(rendered.contains("approved fact"), "{rendered}");
        assert!(rendered.contains("/: commands"), "{rendered}");
    }

    #[test]
    fn side_answers_stay_out_of_the_transcript() {
        let mut app = attached_app();
        app.apply_event(live(ServerEvent::UserMessage {
            content: "main turn question".to_string(),
        }));
        app.apply_event(live(ServerEvent::AgentStateChanged {
            state: "streaming".to_string(),
        }));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 10,
            event: ServerEvent::SideChatQuestion {
                content: "quick side question".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: Some(zeal_protocol::SideChatTarget {
                    backend: BackendKind::Native,
                    model: Some("anthropic/claude-sonnet-4-5".to_string()),
                    acp_agent: None,
                    reasoning_effort: None,
                }),
            },
        });
        assert!(app.is_side_panel_open());
        assert_eq!(app.agent_state(), "streaming");

        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 11,
            event: ServerEvent::SideChatAnswer {
                question_seq: 10,
                content: "isolated side answer".to_string(),
                error: None,
            },
        });
        assert_eq!(app.agent_state(), "streaming");

        let open_render = render_to_string(&app, 100, 24);
        assert!(open_render.contains("main turn question"), "{open_render}");
        assert!(open_render.contains("quick side question"), "{open_render}");
        assert!(
            open_render.contains("asked anthropic/claude-sonnet-4-5 (API)"),
            "{open_render}"
        );
        assert!(
            open_render.contains("isolated side answer"),
            "{open_render}"
        );

        app.toggle_side_panel();
        assert!(!app.is_side_panel_open());
        let closed_render = render_to_string(&app, 100, 24);
        assert!(
            closed_render.contains("main turn question"),
            "{closed_render}"
        );
        assert!(
            !closed_render.contains("quick side question"),
            "side question must not appear in transcript:\n{closed_render}"
        );
        assert!(
            !closed_render.contains("isolated side answer"),
            "side answer must not appear in transcript:\n{closed_render}"
        );
    }

    #[test]
    fn replayed_side_questions_do_not_open_the_panel() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let ask = |seq: u64, content: &str| EventEnvelope {
            session_id: "s1".to_string(),
            seq,
            event: ServerEvent::SideChatQuestion {
                content: content.to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        };
        // The first one never got an answer, for example after a crash.
        app.apply_event(ask(10, "old question"));
        app.apply_event(ask(11, "later question"));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 12,
            event: ServerEvent::SideChatAnswer {
                question_seq: 11,
                content: "later answer".to_string(),
                error: None,
            },
        });
        app.apply_event(live(ServerEvent::ReplayComplete {
            session_id: "s1".to_string(),
            last_seq: 12,
        }));
        assert!(!app.is_side_panel_open());

        app.toggle_side_panel();
        let rendered = render_to_string(&app, 100, 24);
        assert!(rendered.contains("later answer"), "{rendered}");
        assert!(!rendered.contains("thinking"), "{rendered}");

        app.apply_event(ask(13, "new question"));
        let rendered = render_to_string(&app, 100, 24);
        assert!(rendered.contains("thinking"), "{rendered}");

        // A rewind replays the session, and the panel stays as it was.
        app.clear_transcript();
        assert!(app.is_side_panel_open());
        app.reset_for_session(Some("s2".to_string()));
        assert!(!app.is_side_panel_open());
    }

    #[test]
    fn side_panel_keeps_card_and_composer_visible() {
        let mut app = attached_app();
        app.apply_event(live(ServerEvent::UserMessage {
            content: "MAIN_TRANSCRIPT_LINE".to_string(),
        }));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 10,
            event: ServerEvent::SideChatQuestion {
                content: "SIDE_Q".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 11,
            event: ServerEvent::SideChatAnswer {
                question_seq: 10,
                content: "SIDE_A".to_string(),
                error: None,
            },
        });
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-side-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run cargo test".to_string(),
            detail: "{}".to_string(),
            details: None,
        }));
        for c in "draft_msg".chars() {
            app.handle_input_char(c);
        }

        let tall = render_to_string(&app, 80, 24);
        assert!(tall.contains("MAIN_TRANSCRIPT_LINE"), "{tall}");
        assert!(tall.contains("SIDE_A"), "{tall}");
        assert!(tall.contains("[Ctrl+Y] Allow once"), "{tall}");
        assert!(tall.contains("> draft_msg"), "{tall}");

        let short = render_to_string(&app, 80, 16);
        assert!(
            !short.contains("MAIN_TRANSCRIPT_LINE"),
            "below 24 rows, open side panel replaces transcript:\n{short}"
        );
        assert!(short.contains("SIDE_A"), "{short}");
        assert!(short.contains("[Ctrl+Y] Allow once"), "{short}");
        assert!(short.contains("> draft_msg"), "{short}");
    }

    #[test]
    fn attachments_and_failures_are_one_line() {
        let mut app = attached_app();
        app.apply_event(live(ServerEvent::ContextAttached {
            items: vec![
                zeal_protocol::AttachedItem {
                    label: "src/a.rs".to_string(),
                    bytes: 3_100,
                    truncated: false,
                    error: None,
                },
                zeal_protocol::AttachedItem {
                    label: "github:pr/123".to_string(),
                    bytes: 8_000,
                    truncated: true,
                    error: None,
                },
                zeal_protocol::AttachedItem {
                    label: ".env".to_string(),
                    bytes: 0,
                    truncated: false,
                    error: Some("protected".to_string()),
                },
            ],
        }));
        app.apply_event(live(ServerEvent::ExtensionNotice {
            source: "mcp:docs".to_string(),
            message: "server timed out".to_string(),
        }));

        let rendered = render_to_string(&app, 140, 24);
        let expected =
            "attached: src/a.rs (3.1k), github:pr/123 (8.0k, cut) · failed: .env (protected)";
        assert!(
            rendered.lines().any(|line| line.contains(expected)),
            "expected one-line attachment summary {expected:?} in:\n{rendered}"
        );
        assert!(
            rendered.contains("mcp:docs: server timed out"),
            "expected extension notice in:\n{rendered}"
        );
    }

    #[test]
    fn extension_lists_show_state_and_reason() {
        let event = || {
            direct(ServerEvent::ExtensionList {
                servers: vec![zeal_protocol::McpServerInfo {
                    name: "project-docs".to_string(),
                    scope: zeal_protocol::ExtensionScope::Project,
                    target: "docs.example.com".to_string(),
                    state: zeal_protocol::McpServerState::Failed,
                    tools: Vec::new(),
                    variables: vec!["DOCS_TOKEN".to_string()],
                    detail: Some("connection refused".to_string()),
                }],
                plugins: vec![zeal_protocol::PluginInfo {
                    id: "bad-plugin".to_string(),
                    name: "Bad".to_string(),
                    enabled: false,
                    mentions: Vec::new(),
                    error: Some("unknown key 'foo'".to_string()),
                }],
                skills: vec![zeal_protocol::SkillInfo {
                    name: "review".to_string(),
                    description: "code review".to_string(),
                    scope: zeal_protocol::ExtensionScope::Project,
                    path: ".zeal/skills/review/SKILL.md".to_string(),
                    bytes: 1_200,
                    state: zeal_protocol::SkillState::Shadowed,
                    detail: Some("shadowed by global skill".to_string()),
                }],
            })
        };

        let mut app = attached_app();
        app.expect_extension_list(crate::slash::ExtensionSection::Servers);
        app.apply_event(event());
        let servers_out = render_to_string(&app, 120, 24);
        assert!(servers_out.contains("project-docs"), "{servers_out}");
        assert!(servers_out.contains("failed"), "{servers_out}");
        assert!(servers_out.contains("connection refused"), "{servers_out}");
        assert!(!servers_out.contains("bad-plugin"), "{servers_out}");
        assert!(
            !servers_out.contains("shadowed by global skill"),
            "{servers_out}"
        );

        let mut app = attached_app();
        app.expect_extension_list(crate::slash::ExtensionSection::Plugins);
        app.apply_event(event());
        let plugins_out = render_to_string(&app, 120, 24);
        assert!(plugins_out.contains("bad-plugin"), "{plugins_out}");
        assert!(plugins_out.contains("unknown key 'foo'"), "{plugins_out}");
        assert!(!plugins_out.contains("project-docs"), "{plugins_out}");
        assert!(
            !plugins_out.contains("shadowed by global skill"),
            "{plugins_out}"
        );

        let mut app = attached_app();
        app.expect_extension_list(crate::slash::ExtensionSection::Skills);
        app.apply_event(event());
        let skills_out = render_to_string(&app, 120, 24);
        assert!(skills_out.contains("review"), "{skills_out}");
        assert!(skills_out.contains("shadowed"), "{skills_out}");
        assert!(
            skills_out.contains("shadowed by global skill"),
            "{skills_out}"
        );
        assert!(!skills_out.contains("project-docs"), "{skills_out}");
        assert!(!skills_out.contains("bad-plugin"), "{skills_out}");
    }

    #[test]
    fn mcp_approval_names_the_server_and_hidden_text() {
        let mut app = attached_app();
        let long_args = (1..=120)
            .map(|i| format!("arg{i:03}=value{i:03}"))
            .collect::<Vec<_>>()
            .join(" ");
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-mcp-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "mcp__project-docs__search".to_string(),
            summary: "Search docs".to_string(),
            detail: long_args,
            details: None,
        }));

        let rendered = render_to_string(&app, 80, 24);
        assert!(rendered.contains("project-docs"), "{rendered}");
        assert!(rendered.contains("project server"), "{rendered}");
        assert!(rendered.contains("arg001=value001"), "{rendered}");
        assert!(
            rendered.contains("more chars hidden"),
            "expected hidden character count in:\n{rendered}"
        );

        // Resolve req-mcp-1 before testing the non-project MCP server card.
        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-mcp-1".to_string(),
            decision: zeal_protocol::PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        }));

        // Non-project MCP server names the server without saying "project server".
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-mcp-2".to_string(),
            session_id: "s1".to_string(),
            tool_name: "mcp__github__pull_request_read".to_string(),
            summary: "Read PR".to_string(),
            detail: "{\"pullNumber\":123}".to_string(),
            details: None,
        }));
        let global_rendered = render_to_string(&app, 80, 24);
        assert!(global_rendered.contains("github"), "{global_rendered}");
        assert!(
            !global_rendered.contains("project server"),
            "non-project server must not be labeled project server:\n{global_rendered}"
        );
    }

    #[test]
    fn a_long_tool_name_cannot_hide_the_project_server_label() {
        let mut app = attached_app();
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-mcp-3".to_string(),
            session_id: "s1".to_string(),
            tool_name: format!("mcp__project-docs__{}", "x".repeat(45)),
            summary: "Search docs".to_string(),
            detail: "{}".to_string(),
            details: None,
        }));
        let rendered = render_to_string(&app, 80, 24);
        assert!(
            rendered.contains("[server: project-docs, project server]"),
            "{rendered}"
        );
    }

    #[test]
    fn server_text_cannot_control_the_terminal() {
        let mut app = attached_app();
        let nasty = "hi\x1b[2J\u{202e}evil";
        app.apply_event(live(ServerEvent::ExtensionNotice {
            source: format!("mcp:{nasty}"),
            message: format!("msg:{nasty}"),
        }));
        app.apply_event(live(ServerEvent::ContextAttached {
            items: vec![zeal_protocol::AttachedItem {
                label: format!("lbl:{nasty}"),
                bytes: 10,
                truncated: false,
                error: Some(format!("err:{nasty}")),
            }],
        }));
        app.apply_event(live(ServerEvent::ToolCallStarted {
            call_id: "c1".to_string(),
            tool_name: format!("mcp__srv__{nasty}"),
            input_summary: nasty.to_string(),
            target: None,
            detail: None,
        }));
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-esc".to_string(),
            session_id: "s1".to_string(),
            tool_name: "mcp__srv__tool".to_string(),
            summary: nasty.to_string(),
            detail: nasty.to_string(),
            details: None,
        }));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 20,
            event: ServerEvent::SideChatQuestion {
                content: "q".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 21,
            event: ServerEvent::SideChatAnswer {
                question_seq: 20,
                content: nasty.to_string(),
                error: None,
            },
        });

        let rendered = render_to_string(&app, 120, 30);
        assert!(
            !rendered.contains('\x1b'),
            "raw ESC must never appear in rendered output:\n{rendered}"
        );
        assert!(
            !rendered.contains('\u{202e}'),
            "raw bidi override must never appear in rendered output:\n{rendered}"
        );
        assert!(
            rendered.contains("\\u{1b}") && rendered.contains("\\u{202e}"),
            "control/bidi sequences must be escaped visibly:\n{rendered}"
        );
    }

    #[test]
    fn an_update_is_shown_once_and_never_installed() {
        let status = |latest: Option<&str>, message: &str| {
            direct(ServerEvent::UpdateStatus {
                current_version: "0.1.0".to_string(),
                latest_version: latest.map(str::to_string),
                message: message.to_string(),
                state: zeal_protocol::UpdateState::Current,
            })
        };
        let available = || {
            status(
                Some("9.9.9"),
                "Zeal 9.9.9 is available. Run `zeal update`.\u{202e}",
            )
        };
        let shown = |app: &TuiApp| {
            render_to_string(app, 100, 30)
                .matches("Run `zeal update`")
                .count()
        };
        let replayed = || {
            direct(ServerEvent::ReplayComplete {
                session_id: "s1".to_string(),
                last_seq: 1,
            })
        };
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));

        // A history that is still to come would push the line away or clear it.
        app.apply_event(available());
        app.apply_event(live(ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "t".to_string(),
        }));
        app.apply_event(replayed());
        app.take_commands();
        assert_eq!(shown(&app), 1);
        assert!(
            render_to_string(&app, 100, 30).contains("\\u{202e}"),
            "text of the daemon is escaped"
        );

        app.apply_event(available());
        assert_eq!(shown(&app), 1);
        assert!(app.take_commands().is_empty(), "nothing is installed");

        app.reset_for_session(Some("s1".to_string()));
        app.apply_event(replayed());
        app.apply_event(available());
        assert_eq!(shown(&app), 0, "also after the transcript was cleared");

        app.apply_event(status(None, "Zeal 0.1.0 is up to date."));
        assert!(!render_to_string(&app, 100, 30).contains("up to date"));

        app.apply_event(status(
            Some("10.0.0"),
            "Zeal 10.0.0 is available. Run `zeal update`.",
        ));
        assert_eq!(shown(&app), 1);
    }

    #[test]
    fn the_config_tab_shows_the_last_update_result() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.open_settings_modal(SettingsTab::Config);
        app.apply_event(direct(ServerEvent::SettingsSnapshot {
            raw_toml: "".into(),
            sha256: String::new(),
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        }));
        let rendered = render_to_string(&app, 100, 30);
        assert!(rendered.contains("Updates: no result yet"), "{rendered}");

        app.apply_event(direct(ServerEvent::UpdateStatus {
            current_version: "0.1.0".to_string(),
            latest_version: None,
            message: "Zeal 0.1.0 is up to date.\u{1b}".to_string(),
            state: zeal_protocol::UpdateState::Current,
        }));
        let rendered = render_to_string(&app, 100, 30);
        assert!(
            rendered.contains("Updates: Zeal 0.1.0 is up to date.\\u{1b}"),
            "{rendered}"
        );
    }

    fn render_buffer(app: &TuiApp, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("create test terminal");
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw frame");
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn assert_buffer_monochrome(buf: &ratatui::buffer::Buffer, context: &str) {
        use ratatui::style::Color;
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let cell = &buf[(x, y)];
                assert_eq!(
                    cell.fg,
                    Color::Reset,
                    "{context}: cell ({x},{y}) {:?} has non-Reset fg {:?}",
                    cell.symbol(),
                    cell.fg
                );
                assert_eq!(
                    cell.bg,
                    Color::Reset,
                    "{context}: cell ({x},{y}) {:?} has non-Reset bg {:?}",
                    cell.symbol(),
                    cell.bg
                );
            }
        }
    }

    fn assert_buffer_readable_palette(buf: &ratatui::buffer::Buffer, context: &str) {
        use ratatui::style::Color;
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let cell = &buf[(x, y)];
                if cell.bg == Color::Reset {
                    assert!(
                        !matches!(
                            cell.fg,
                            Color::White
                                | Color::Black
                                | Color::Gray
                                | Color::DarkGray
                                | Color::LightRed
                                | Color::LightGreen
                                | Color::LightYellow
                                | Color::LightBlue
                                | Color::LightMagenta
                                | Color::LightCyan
                        ),
                        "{context}: cell ({x},{y}) {:?} uses unreadable fg {:?} on default bg",
                        cell.symbol(),
                        cell.fg
                    );
                }
            }
        }
    }

    fn build_rich_app(theme: Theme) -> TuiApp {
        use zeal_protocol::{
            ApiKeySource, CrossReviewSummary, DiffHunk, DiffLine, DiffLineKind, FileDiff,
            FileDiffStatus, LlmProviderKind, ProviderKeyStatus, ReviewFinding, ReviewSeverity,
            TaskIsolation, TaskStatus, TaskSummary,
        };

        let mut app = TuiApp::with_theme(ConnectionMode::Daemon, Some("s1".to_string()), theme);
        let env = |seq, event| EventEnvelope {
            session_id: "s1".to_string(),
            seq,
            event,
        };
        app.apply_event(env(
            1,
            ServerEvent::UserMessage {
                content: "check status".to_string(),
            },
        ));
        app.apply_event(env(
            2,
            ServerEvent::ThinkingDelta {
                text: "planning".to_string(),
            },
        ));
        app.apply_event(env(
            3,
            ServerEvent::ToolCallStarted {
                call_id: "ok-1".to_string(),
                tool_name: "Read".to_string(),
                input_summary: "src/lib.rs".to_string(),
                target: Some("src/lib.rs".to_string()),
                detail: None,
            },
        ));
        app.apply_event(env(
            4,
            ServerEvent::ToolCallCompleted {
                call_id: "ok-1".to_string(),
                is_error: false,
                summary: "42 lines".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Completed),
                duration_ms: Some(15),
                output_preview: None,
                total_output_bytes: None,
                truncated: false,
                has_more_output: false,
            },
        ));
        app.apply_event(env(
            5,
            ServerEvent::ToolCallStarted {
                call_id: "err-1".to_string(),
                tool_name: "Bash".to_string(),
                input_summary: "cargo test".to_string(),
                target: Some("cargo test".to_string()),
                detail: None,
            },
        ));
        app.apply_event(env(
            6,
            ServerEvent::ToolCallCompleted {
                call_id: "err-1".to_string(),
                is_error: true,
                summary: "exit 1".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Failed),
                duration_ms: Some(250),
                output_preview: None,
                total_output_bytes: None,
                truncated: false,
                has_more_output: false,
            },
        ));
        app.apply_event(env(
            7,
            ServerEvent::ToolCallStarted {
                call_id: "run-1".to_string(),
                tool_name: "Grep".to_string(),
                input_summary: "Theme".to_string(),
                target: Some("Theme".to_string()),
                detail: None,
            },
        ));
        app.apply_event(env(
            8,
            ServerEvent::TokenDelta {
                text: "# Summary\nCheck **bold** and `code`.\n```rust\nfn main() {}\n```"
                    .to_string(),
            },
        ));
        // Keep tools expanded so status indicators render in the transcript.
        app.toggle_tool_tree();
        app.apply_event(env(
            9,
            ServerEvent::PermissionRequested {
                request_id: "req-1".to_string(),
                session_id: "s1".to_string(),
                tool_name: "Bash".to_string(),
                summary: "Run deploy".to_string(),
                detail: "{\"command\":\"deploy\"}".to_string(),
                details: None,
            },
        ));
        app.apply_event(direct(ServerEvent::WorkspaceTrustStatus {
            workspace_root: "/repo".to_string(),
            state: WorkspaceTrustState::Untrusted,
            bundle_sha256: Some("aa".repeat(32)),
            files: vec![ProjectConfigFile {
                path: ".zeal/config.toml".to_string(),
                content: "enabled = true".to_string(),
            }],
            notices: vec!["untrusted config".to_string()],
        }));
        // Close auto-opened trust modal so main view renders first.
        app.dismiss_trust_review();
        app.apply_event(env(
            11,
            ServerEvent::SessionList {
                sessions: vec![SessionSummary {
                    account: None,
                    session_id: "s1".to_string(),
                    title: "Main Session".to_string(),
                    workspace_root: "/repo".to_string(),
                    active_backend: BackendKind::Native,
                    model: None,
                    acp_agent: None,
                    reasoning_effort: None,
                    autonomy_mode: AutonomyMode::Supervised,
                    created_at: 1_760_000_000,
                    last_message_at: 1_760_000_000,
                    activity: zeal_protocol::SessionActivity::default(),
                    pinned: false,
                    archived: false,
                }],
            },
        ));
        app.apply_event(env(
            12,
            ServerEvent::DiffUpdated {
                worktree_id: "wt-1".to_string(),
                files: vec![FileDiff {
                    path: "src/app.rs".to_string(),
                    status: FileDiffStatus::Modified,
                    hunks: vec![DiffHunk {
                        id: "h1".to_string(),
                        old_start: 1,
                        old_lines: 2,
                        new_start: 1,
                        new_lines: 2,
                        lines: vec![
                            DiffLine {
                                kind: DiffLineKind::Context,
                                content: "let x = 1;".to_string(),
                            },
                            DiffLine {
                                kind: DiffLineKind::Remove,
                                content: "let y = 2;".to_string(),
                            },
                            DiffLine {
                                kind: DiffLineKind::Add,
                                content: "let y = 3;".to_string(),
                            },
                        ],
                    }],
                }],
            },
        ));
        app.apply_event(env(
            13,
            ServerEvent::CrossReviewCompleted {
                review: CrossReviewSummary {
                    id: "rev-1".to_string(),
                    session_id: "s1".to_string(),
                    worktree_id: "wt-1".to_string(),
                    author_backend: BackendKind::Native,
                    reviewer_backend: BackendKind::Claude,
                    status: "completed".to_string(),
                    findings: vec![
                        ReviewFinding {
                            file: "src/app.rs".to_string(),
                            line: Some(2),
                            severity: ReviewSeverity::Critical,
                            comment: "check bounds".to_string(),
                        },
                        ReviewFinding {
                            file: "src/app.rs".to_string(),
                            line: Some(1),
                            severity: ReviewSeverity::Warning,
                            comment: "unused".to_string(),
                        },
                    ],
                    created_at: 1_760_000_000,
                },
            },
        ));
        app.apply_event(env(
            14,
            ServerEvent::TaskQueueUpdated {
                tasks: vec![
                    TaskSummary {
                        id: "t-1".to_string(),
                        workspace_root: "/repo".to_string(),
                        session_id: Some("s1".to_string()),
                        prompt: "run tests".to_string(),
                        backend: Some(BackendKind::Native),
                        acp_agent: None,
                        isolation: TaskIsolation::Worktree,
                        autonomy_mode: AutonomyMode::Supervised,
                        status: TaskStatus::Done,
                        worktree_id: None,
                        error: None,
                        created_at: 1_760_000_000,
                        finished_at: None,
                    },
                    TaskSummary {
                        id: "t-2".to_string(),
                        workspace_root: "/repo".to_string(),
                        session_id: Some("s1".to_string()),
                        prompt: "lint".to_string(),
                        backend: Some(BackendKind::Native),
                        acp_agent: None,
                        isolation: TaskIsolation::Worktree,
                        autonomy_mode: AutonomyMode::Supervised,
                        status: TaskStatus::Failed,
                        worktree_id: None,
                        error: Some("failed".to_string()),
                        created_at: 1_760_000_000,
                        finished_at: None,
                    },
                ],
            },
        ));
        app.apply_event(env(
            15,
            ServerEvent::SettingsSnapshot {
                raw_toml: SecretText::new(String::new()),
                sha256: "0".repeat(64),
                provider_keys: vec![ProviderKeyStatus {
                    provider: LlmProviderKind::Anthropic,
                    source: ApiKeySource::Keychain,
                }],
                available_backends: Vec::new(),
                restart_required: vec!["ipc".to_string()],
                problem: Some("bad syntax".to_string()),
                sandbox_support: None,
                setup_status: None,
                has_prior_sessions: false,
                provider_health: Vec::new(),
            },
        ));
        app
    }

    #[test]
    fn monochrome_mode_renders_no_explicit_colors_and_keeps_focus_and_status_markers() {
        use crate::theme::ColorMode;
        use ratatui::style::Modifier;

        let mode = ColorMode::from_env(Some("1"), Some("xterm-256color"));
        assert_eq!(mode, ColorMode::Monochrome);

        let mut app = build_rich_app(Theme::new(mode));

        // 1. Main view with transcript, expanded tools, approval card, and status bar.
        let main_buf = render_buffer(&app, 120, 36);
        assert_buffer_monochrome(&main_buf, "main view");
        let main_text = buffer_text(&main_buf);
        assert!(
            main_text.contains("[WARN] READ-ONLY: untrusted config"),
            "{main_text}"
        );
        assert!(
            main_text.contains("[APPROVAL] Permission Required"),
            "{main_text}"
        );
        assert!(main_text.contains("✓ [OK]"), "{main_text}");
        assert!(main_text.contains("✗ [ERR]"), "{main_text}");
        assert!(main_text.contains("… [RUN]"), "{main_text}");
        // Status bar uses REVERSED modifier so it stays distinct without color.
        assert!(
            main_buf[(0, 0)].modifier.contains(Modifier::REVERSED),
            "status bar must use REVERSED in monochrome mode"
        );

        // 2. Sessions modal keeps selection visible via REVERSED + ▶ marker.
        app.open_sessions_modal();
        let sess_buf = render_buffer(&app, 100, 30);
        assert_buffer_monochrome(&sess_buf, "sessions modal");
        let sess_text = buffer_text(&sess_buf);
        assert!(sess_text.contains("▶ Main Session"), "{sess_text}");
        assert!(
            (0..sess_buf.area.height).any(|y| (0..sess_buf.area.width)
                .any(|x| sess_buf[(x, y)].modifier.contains(Modifier::REVERSED) && y > 0)),
            "selected row in sessions modal must use REVERSED in monochrome mode"
        );

        // 3. Diff review modal (opened before diff + review events arrive).
        app.open_diff_review_modal();
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 20,
            event: ServerEvent::DiffUpdated {
                worktree_id: "wt-1".to_string(),
                files: vec![zeal_protocol::FileDiff {
                    path: "src/app.rs".to_string(),
                    status: zeal_protocol::FileDiffStatus::Modified,
                    hunks: vec![zeal_protocol::DiffHunk {
                        id: "h1".to_string(),
                        old_start: 1,
                        old_lines: 2,
                        new_start: 1,
                        new_lines: 2,
                        lines: vec![
                            zeal_protocol::DiffLine {
                                kind: zeal_protocol::DiffLineKind::Context,
                                content: "let x = 1;".to_string(),
                            },
                            zeal_protocol::DiffLine {
                                kind: zeal_protocol::DiffLineKind::Remove,
                                content: "let y = 2;".to_string(),
                            },
                            zeal_protocol::DiffLine {
                                kind: zeal_protocol::DiffLineKind::Add,
                                content: "let y = 3;".to_string(),
                            },
                        ],
                    }],
                }],
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 21,
            event: ServerEvent::CrossReviewCompleted {
                review: zeal_protocol::CrossReviewSummary {
                    id: "rev-1".to_string(),
                    session_id: "s1".to_string(),
                    worktree_id: "wt-1".to_string(),
                    author_backend: BackendKind::Native,
                    reviewer_backend: BackendKind::Claude,
                    status: "completed".to_string(),
                    findings: vec![
                        zeal_protocol::ReviewFinding {
                            file: "src/app.rs".to_string(),
                            line: Some(2),
                            severity: zeal_protocol::ReviewSeverity::Critical,
                            comment: "check bounds".to_string(),
                        },
                        zeal_protocol::ReviewFinding {
                            file: "src/app.rs".to_string(),
                            line: Some(1),
                            severity: zeal_protocol::ReviewSeverity::Warning,
                            comment: "unused".to_string(),
                        },
                    ],
                    created_at: 1_760_000_000,
                },
            },
        });
        let diff_buf = render_buffer(&app, 110, 30);
        assert_buffer_monochrome(&diff_buf, "diff modal");
        let diff_text = buffer_text(&diff_buf);
        assert!(diff_text.contains("[CRITICAL]"), "{diff_text}");
        assert!(diff_text.contains("[WARN]"), "{diff_text}");

        // 4. Queue modal.
        app.open_queue_modal();
        let queue_buf = render_buffer(&app, 100, 30);
        assert_buffer_monochrome(&queue_buf, "queue modal");
        let queue_text = buffer_text(&queue_buf);
        assert!(queue_text.contains("[done"), "{queue_text}");
        assert!(queue_text.contains("[failed"), "{queue_text}");

        // 5. Settings modal (Config tab with error & restart warning + active tab bracket).
        app.open_settings_modal(SettingsTab::Config);
        app.apply_event(direct(ServerEvent::SettingsSnapshot {
            raw_toml: SecretText::new(String::new()),
            sha256: "0".repeat(64),
            provider_keys: vec![zeal_protocol::ProviderKeyStatus {
                provider: zeal_protocol::LlmProviderKind::Anthropic,
                source: zeal_protocol::ApiKeySource::Keychain,
            }],
            available_backends: Vec::new(),
            restart_required: vec!["ipc".to_string()],
            problem: Some("bad syntax".to_string()),
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        }));
        let settings_buf = render_buffer(&app, 100, 30);
        assert_buffer_monochrome(&settings_buf, "settings modal");
        let settings_text = buffer_text(&settings_buf);
        assert!(settings_text.contains("[Config]"), "{settings_text}");
        assert!(
            settings_text.contains("[WARN] Takes effect after a restart"),
            "{settings_text}"
        );
        assert!(
            settings_text.contains("[ERR] bad syntax"),
            "{settings_text}"
        );
    }

    #[test]
    fn empty_no_color_preserves_color_mode_with_readable_light_dark_palette() {
        use crate::theme::ColorMode;
        use ratatui::style::Color;

        let mode = ColorMode::from_env(Some(""), None);
        assert_eq!(mode, ColorMode::Color);

        let mut app = build_rich_app(Theme::new(mode));

        let main_buf = render_buffer(&app, 120, 36);
        assert_buffer_readable_palette(&main_buf, "main view");
        let has_color = (0..main_buf.area.height).any(|y| {
            (0..main_buf.area.width)
                .any(|x| main_buf[(x, y)].fg != Color::Reset || main_buf[(x, y)].bg != Color::Reset)
        });
        assert!(has_color, "empty NO_COLOR should preserve ANSI colors");

        app.open_diff_review_modal();
        let diff_buf = render_buffer(&app, 110, 30);
        assert_buffer_readable_palette(&diff_buf, "diff modal");

        app.open_queue_modal();
        let queue_buf = render_buffer(&app, 100, 30);
        assert_buffer_readable_palette(&queue_buf, "queue modal");

        app.open_settings_modal(SettingsTab::Config);
        let settings_buf = render_buffer(&app, 100, 30);
        assert_buffer_readable_palette(&settings_buf, "settings modal");
    }

    fn make_session(id: &str, title: &str) -> zeal_protocol::SessionSummary {
        zeal_protocol::SessionSummary {
            account: None,
            session_id: id.to_string(),
            title: title.to_string(),
            workspace_root: ".".to_string(),
            autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
            active_backend: zeal_protocol::BackendKind::Claude,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            pinned: false,
            archived: false,
            last_message_at: 1,
            created_at: 1,
            activity: zeal_protocol::SessionActivity::default(),
        }
    }

    #[test]
    fn sessions_modal_scrolls_100_sessions_at_80x24_and_keeps_new_session_visible() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s-000".to_string()));
        let sessions: Vec<_> = (0..105)
            .map(|i| make_session(&format!("s-{i:03}"), &format!("session-{i:03}")))
            .collect();
        app.apply_event(direct(ServerEvent::SessionList { sessions }));
        app.open_sessions_modal();

        let top = render_to_string(&app, 80, 24);
        assert!(top.contains("▶ session-000"), "{top}");
        assert!(!top.contains("session-099"), "{top}");

        for _ in 0..50 {
            app.modal_move_down();
        }
        assert_eq!(app.active_modal(), &ActiveModal::Sessions { selected: 50 });
        let mid = render_to_string(&app, 80, 24);
        assert!(mid.contains("▶ session-050"), "{mid}");
        assert!(!mid.contains("session-000"), "{mid}");

        // Selection is preserved and stays visible across resizes.
        let small = render_to_string(&app, 60, 10);
        assert_eq!(app.active_modal(), &ActiveModal::Sessions { selected: 50 });
        assert!(small.contains("▶ session-050"), "{small}");

        let large = render_to_string(&app, 120, 35);
        assert_eq!(app.active_modal(), &ActiveModal::Sessions { selected: 50 });
        assert!(large.contains("▶ session-050"), "{large}");

        // Navigate all the way to trailing "+ New session" entry (index 105).
        for _ in 0..55 {
            app.modal_move_down();
        }
        assert_eq!(app.active_modal(), &ActiveModal::Sessions { selected: 105 });
        let bottom = render_to_string(&app, 80, 24);
        assert!(bottom.contains("▶ + New session"), "{bottom}");
        assert!(bottom.contains("session-104"), "{bottom}");

        // Navigate back to the top.
        for _ in 0..105 {
            app.modal_move_up();
        }
        assert_eq!(app.active_modal(), &ActiveModal::Sessions { selected: 0 });
        let back_top = render_to_string(&app, 80, 24);
        assert!(back_top.contains("▶ session-000"), "{back_top}");
    }

    #[test]
    fn overflowing_selectors_scroll_and_preserve_selection_on_resize() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));

        // ModelMode selector overflowing a short terminal.
        app.open_model_mode_modal();
        let last_mode = MODEL_MODE_OPTIONS.len() - 1;
        for _ in 0..last_mode {
            app.modal_move_down();
        }
        assert_eq!(
            app.active_modal(),
            &ActiveModal::ModelMode {
                selected: last_mode
            }
        );
        let short_mode = render_to_string(&app, 80, 10);
        assert!(short_mode.contains("▶ Backend: Echo"), "{short_mode}");
        let tiny_mode = render_to_string(&app, 50, 10);
        assert_eq!(
            app.active_modal(),
            &ActiveModal::ModelMode {
                selected: last_mode
            }
        );
        assert!(tiny_mode.contains("▶ Backend: Echo"), "{tiny_mode}");
        let wide_mode = render_to_string(&app, 80, 24);
        assert!(wide_mode.contains("▶ Backend: Echo"), "{wide_mode}");

        // Handoff selector overflowing a short terminal.
        app.open_handoff_modal();
        let last_handoff = HANDOFF_OPTIONS.len() - 1;
        for _ in 0..last_handoff {
            app.modal_move_down();
        }
        assert_eq!(
            app.active_modal(),
            &ActiveModal::Handoff {
                selected: last_handoff
            }
        );
        let short_handoff = render_to_string(&app, 80, 10);
        assert!(
            short_handoff.contains("▶ Handoff to Echo"),
            "{short_handoff}"
        );
        let tiny_handoff = render_to_string(&app, 50, 10);
        assert_eq!(
            app.active_modal(),
            &ActiveModal::Handoff {
                selected: last_handoff
            }
        );
        assert!(tiny_handoff.contains("▶ Handoff to Echo"), "{tiny_handoff}");

        // Rewind selector overflowing and resizing.
        app.open_rewind_modal();
        let checkpoints: Vec<_> = (0..25)
            .map(|i| {
                checkpoint(
                    &format!("cp-{i:02}"),
                    CheckpointKind::Turn,
                    &format!("turn-{i:02}"),
                )
            })
            .collect();
        app.apply_event(direct(ServerEvent::CheckpointList {
            session_id: "s1".to_string(),
            checkpoints,
        }));
        for _ in 0..20 {
            app.modal_move_down();
        }
        assert_eq!(
            app.active_modal(),
            &ActiveModal::Rewind {
                selected: 20,
                confirm: false
            }
        );
        let rewind_small = render_to_string(&app, 60, 10);
        assert!(rewind_small.contains("turn-20"), "{rewind_small}");
        let rewind_large = render_to_string(&app, 100, 24);
        assert_eq!(
            app.active_modal(),
            &ActiveModal::Rewind {
                selected: 20,
                confirm: false
            }
        );
        assert!(rewind_large.contains("turn-20"), "{rewind_large}");
    }

    #[test]
    fn sessions_modal_truncates_long_and_multibyte_names_readably() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let long_ascii = "Investigate-very-long-session-name-".repeat(4);
        let long_utf8 = "日本語セッション名🚀café-résumé-".repeat(4);
        app.apply_event(direct(ServerEvent::SessionList {
            sessions: vec![
                make_session("s1", &long_ascii),
                make_session("s2", &long_utf8),
            ],
        }));
        app.open_sessions_modal();

        let view = render_to_string(&app, 80, 24);
        assert!(view.contains("▶ Investigate-"), "{view}");
        assert!(
            view.contains("..."),
            "expected ellipsis truncation:\n{view}"
        );
        assert!(view.contains("(claude, Supervised)"), "{view}");

        app.modal_move_down();
        let utf8_view = render_to_string(&app, 80, 24);
        assert!(utf8_view.contains("▶ 日"), "{utf8_view}");
        assert!(
            utf8_view.contains("... (claude, Supervised)"),
            "{utf8_view}"
        );

        // Narrow viewport does not panic on multibyte characters and still shows marker.
        let narrow = render_to_string(&app, 40, 12);
        assert!(narrow.contains("▶ 日"), "{narrow}");
        assert!(narrow.contains("..."), "{narrow}");

        // Display-width truncation stays within column budget for wide UTF-8 chars.
        let truncated = truncate_single_line("▶ 日本語テストセッション🚀", 12);
        assert!(
            Span::raw(truncated.as_str()).width() <= 12,
            "width exceeded budget: {truncated:?}"
        );
        assert!(truncated.ends_with("..."), "{truncated:?}");
    }

    #[test]
    fn overlapping_permissions_preserve_earlier_show_count_and_restore_next() {
        let mut app = attached_app();
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run cargo test".to_string(),
            detail: "cargo test --workspace".to_string(),
            details: None,
        }));
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-2".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Write".to_string(),
            summary: "Write src/lib.rs".to_string(),
            detail: "src/lib.rs".to_string(),
            details: None,
        }));

        assert_eq!(app.pending_approval_count(), 2);
        assert_eq!(app.selected_approval_index(), Some(0));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-1")
        );
        assert_eq!(app.pending_approvals().len(), 2);

        let wide = render_to_string(&app, 80, 24);
        assert!(wide.contains("Permission Required (1 of 2)"), "{wide}");
        assert!(wide.contains("Run cargo test"), "{wide}");
        assert!(wide.contains("[Tab] Next"), "{wide}");

        // Narrow viewport drops the [Tab] Next hint rather than truncating decisions.
        let narrow = render_to_string(&app, 44, 24);
        assert!(narrow.contains("Permission Required (1 of 2)"), "{narrow}");
        assert!(
            narrow.contains("^Y:Once") && narrow.contains("^X:Deny"),
            "{narrow}"
        );
        assert!(!narrow.contains("[Tab] Next"), "{narrow}");

        // Duplicate request_id updates in place without duplicating the entry.
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run cargo test (updated)".to_string(),
            detail: "cargo test -p zeal-tui".to_string(),
            details: None,
        }));
        assert_eq!(app.pending_approval_count(), 2);
        assert_eq!(app.selected_approval_index(), Some(0));
        assert_eq!(
            app.pending_approval().map(|p| p.summary.as_str()),
            Some("Run cargo test (updated)")
        );

        // Settings modal shows the plural waiting count when 2 approvals are pending.
        app.open_settings_modal(SettingsTab::Config);
        let settings_two = render_to_string(&app, 100, 30);
        assert!(
            settings_two.contains("2 approvals waiting | Esc: close"),
            "{settings_two}"
        );
        app.close_modal();

        // Resolving req-1 restores req-2 as the single active approval.
        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-1".to_string(),
            decision: zeal_protocol::PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        }));
        assert_eq!(app.pending_approval_count(), 1);
        assert_eq!(app.selected_approval_index(), Some(0));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-2")
        );

        let single = render_to_string(&app, 80, 24);
        assert!(single.contains("Permission Required"), "{single}");
        assert!(!single.contains("(1 of 1)"), "{single}");
        assert!(!single.contains("[Tab] Next"), "{single}");
        assert!(single.contains("Write src/lib.rs"), "{single}");

        app.open_settings_modal(SettingsTab::Config);
        let settings_one = render_to_string(&app, 100, 30);
        assert!(
            settings_one.contains("an approval is waiting | Esc: close"),
            "{settings_one}"
        );
        app.close_modal();

        // Resolving the last approval clears the queue.
        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-2".to_string(),
            decision: zeal_protocol::PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        }));
        assert_eq!(app.pending_approval_count(), 0);
        assert_eq!(app.selected_approval_index(), None);
        assert!(app.pending_approval().is_none());

        app.open_settings_modal(SettingsTab::Config);
        let settings_none = render_to_string(&app, 100, 30);
        assert!(
            settings_none.contains("Tab: next | Esc: close"),
            "{settings_none}"
        );
    }

    #[test]
    fn out_of_order_resolutions_and_cancellations_keep_selected_request_stable() {
        let mut app = attached_app();
        for (id, summary) in [("req-1", "First"), ("req-2", "Second"), ("req-3", "Third")] {
            app.apply_event(live(ServerEvent::PermissionRequested {
                request_id: id.to_string(),
                session_id: "s1".to_string(),
                tool_name: "Bash".to_string(),
                summary: summary.to_string(),
                detail: id.to_string(),
                details: None,
            }));
        }

        // Focus req-2 (index 1).
        app.select_next_approval();
        assert_eq!(app.selected_approval_index(), Some(1));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-2")
        );

        // Resolving an unknown ID is a no-op.
        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-unknown".to_string(),
            decision: zeal_protocol::PermissionDecision::Deny,
            decided_by: "user".to_string(),
        }));
        assert_eq!(app.pending_approval_count(), 3);
        assert_eq!(app.selected_approval_index(), Some(1));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-2")
        );

        // Resolving before selected shifts the index down so req-2 stays focused.
        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-1".to_string(),
            decision: zeal_protocol::PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        }));
        assert_eq!(app.pending_approval_count(), 2);
        assert_eq!(app.selected_approval_index(), Some(0));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-2")
        );

        // Add req-4, move to req-3 (index 1), then resolve req-4 (after selected).
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-4".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Fourth".to_string(),
            detail: "req-4".to_string(),
            details: None,
        }));
        app.select_next_approval();
        assert_eq!(app.selected_approval_index(), Some(1));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-3")
        );

        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-4".to_string(),
            decision: zeal_protocol::PermissionDecision::Deny,
            decided_by: "user".to_string(),
        }));
        assert_eq!(app.pending_approval_count(), 2);
        assert_eq!(app.selected_approval_index(), Some(1));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-3")
        );

        // Resolving the selected tail entry clamps to the remaining item (req-2).
        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-3".to_string(),
            decision: zeal_protocol::PermissionDecision::Deny,
            decided_by: "user".to_string(),
        }));
        assert_eq!(app.pending_approval_count(), 1);
        assert_eq!(app.selected_approval_index(), Some(0));
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-2")
        );

        // Cancelling/denying the last item empties the queue cleanly.
        app.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-2".to_string(),
            decision: zeal_protocol::PermissionDecision::Deny,
            decided_by: "cancelled".to_string(),
        }));
        assert_eq!(app.pending_approval_count(), 0);
        assert_eq!(app.selected_approval_index(), None);
        assert!(app.pending_approval().is_none());
    }

    #[test]
    fn switching_or_restoring_to_save_memory_requires_fresh_full_render() {
        let mut app = attached_app();
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-mem".to_string(),
            session_id: "s1".to_string(),
            tool_name: "save_memory".to_string(),
            summary: "Save memory".to_string(),
            detail: "remember project convention".to_string(),
            details: None,
        }));
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-bash".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run command".to_string(),
            detail: "echo hi".to_string(),
            details: None,
        }));

        assert!(!app.can_approve_pending());
        let _ = render_to_string(&app, 80, 24);
        assert!(app.can_approve_pending());

        // Switching away and back must require a fresh full render for every tool.
        app.select_next_approval();
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-bash")
        );
        assert!(!app.can_approve_pending());
        let _ = render_to_string(&app, 80, 24);
        assert!(app.can_approve_pending());

        app.select_prev_approval();
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-mem")
        );
        assert!(
            !app.can_approve_pending(),
            "returning to save_memory must reset approval_fully_shown"
        );
        let _ = render_to_string(&app, 80, 24);
        assert!(app.can_approve_pending());

        // Identical duplicate event keeps approval_fully_shown; changed detail resets it.
        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-mem".to_string(),
            session_id: "s1".to_string(),
            tool_name: "save_memory".to_string(),
            summary: "Save memory".to_string(),
            detail: "remember project convention".to_string(),
            details: None,
        }));
        assert!(app.can_approve_pending());

        app.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-mem".to_string(),
            session_id: "s1".to_string(),
            tool_name: "save_memory".to_string(),
            summary: "Save memory".to_string(),
            detail: "updated memory content".to_string(),
            details: None,
        }));
        assert!(!app.can_approve_pending());
        let _ = render_to_string(&app, 80, 24);
        assert!(app.can_approve_pending());

        // Resolving an earlier non-memory request that exposes save_memory must also require
        // a fresh full render before save_memory can be approved.
        let mut app2 = attached_app();
        app2.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-bash".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run command".to_string(),
            detail: "echo hi".to_string(),
            details: None,
        }));
        app2.apply_event(live(ServerEvent::PermissionRequested {
            request_id: "req-mem".to_string(),
            session_id: "s1".to_string(),
            tool_name: "save_memory".to_string(),
            summary: "Save memory".to_string(),
            detail: "remember project convention".to_string(),
            details: None,
        }));
        let _ = render_to_string(&app2, 80, 24);
        app2.apply_event(live(ServerEvent::PermissionResolved {
            request_id: "req-bash".to_string(),
            decision: zeal_protocol::PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        }));
        assert_eq!(
            app2.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-mem")
        );
        assert!(
            !app2.can_approve_pending(),
            "restoring to save_memory after resolving earlier request must require fresh render"
        );
        let _ = render_to_string(&app2, 80, 24);
        assert!(app2.can_approve_pending());
    }

    #[test]
    fn replay_and_resync_reconstruct_outstanding_approvals_after_out_of_order_resolution() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let seq_event = |seq: u64, event: ServerEvent| EventEnvelope {
            session_id: "s1".to_string(),
            seq,
            event,
        };

        // Initial replay with three requests and an out-of-order resolution of the middle one.
        app.apply_event(seq_event(
            1,
            ServerEvent::SessionCreated {
                session_id: "s1".to_string(),
                title: "t".to_string(),
            },
        ));
        for (seq, id) in [(2, "req-1"), (3, "req-2"), (4, "req-3")] {
            app.apply_event(seq_event(
                seq,
                ServerEvent::PermissionRequested {
                    request_id: id.to_string(),
                    session_id: "s1".to_string(),
                    tool_name: "Bash".to_string(),
                    summary: format!("Run {id}"),
                    detail: id.to_string(),
                    details: None,
                },
            ));
        }
        app.apply_event(seq_event(
            5,
            ServerEvent::PermissionResolved {
                request_id: "req-2".to_string(),
                decision: zeal_protocol::PermissionDecision::Deny,
                decided_by: "user".to_string(),
            },
        ));
        app.apply_event(seq_event(
            6,
            ServerEvent::ReplayComplete {
                session_id: "s1".to_string(),
                last_seq: 6,
            },
        ));

        let ids: Vec<&str> = app
            .pending_approvals()
            .iter()
            .map(|p| p.request_id.as_str())
            .collect();
        assert_eq!(ids, vec!["req-1", "req-3"]);
        assert_eq!(app.selected_approval_index(), Some(0));

        // Full resync resets and rebuilds only the still-unresolved request.
        app.apply_event(seq_event(
            1,
            ServerEvent::SessionCreated {
                session_id: "s1".to_string(),
                title: "t".to_string(),
            },
        ));
        assert_eq!(app.pending_approval_count(), 0);
        for (seq, id) in [(2, "req-1"), (3, "req-2"), (4, "req-3")] {
            app.apply_event(seq_event(
                seq,
                ServerEvent::PermissionRequested {
                    request_id: id.to_string(),
                    session_id: "s1".to_string(),
                    tool_name: "Bash".to_string(),
                    summary: format!("Run {id}"),
                    detail: id.to_string(),
                    details: None,
                },
            ));
        }
        app.apply_event(seq_event(
            5,
            ServerEvent::PermissionResolved {
                request_id: "req-2".to_string(),
                decision: zeal_protocol::PermissionDecision::Deny,
                decided_by: "user".to_string(),
            },
        ));
        app.apply_event(seq_event(
            6,
            ServerEvent::PermissionResolved {
                request_id: "req-1".to_string(),
                decision: zeal_protocol::PermissionDecision::AllowOnce,
                decided_by: "user".to_string(),
            },
        ));
        app.apply_event(seq_event(
            7,
            ServerEvent::ReplayComplete {
                session_id: "s1".to_string(),
                last_seq: 7,
            },
        ));

        let ids_after: Vec<&str> = app
            .pending_approvals()
            .iter()
            .map(|p| p.request_id.as_str())
            .collect();
        assert_eq!(ids_after, vec!["req-3"]);
        assert_eq!(app.selected_approval_index(), Some(0));
    }

    #[test]
    fn controls_bar_keeps_send_cancel_help_and_detach_discoverable_across_widths() {
        for theme in [Theme::color(), Theme::monochrome()] {
            let mut app = TuiApp::with_theme(ConnectionMode::Daemon, Some("s1".to_string()), theme);

            for (w, h) in [(120, 30), (80, 24)] {
                let buf = render_buffer(&app, w, h);
                if theme.is_monochrome() {
                    assert_buffer_monochrome(&buf, "controls bar");
                }
                let text = buffer_text(&buf);
                assert!(text.contains("Prompt"), "{w}x{h}:\n{text}");
                assert!(text.contains("Enter: send"), "{w}x{h}:\n{text}");
                assert!(text.contains("Esc: cancel"), "{w}x{h}:\n{text}");
                assert!(text.contains("F1 /help"), "{w}x{h}:\n{text}");
                assert!(text.contains("Ctrl+C: detach"), "{w}x{h}:\n{text}");
            }

            let compact = render_to_string(&app, 40, 10);
            assert!(compact.contains("send"), "40x10:\n{compact}");
            assert!(compact.contains("cancel"), "40x10:\n{compact}");
            assert!(compact.contains("/help"), "40x10:\n{compact}");
            assert!(compact.contains("detach"), "40x10:\n{compact}");

            // Context-sensitive controls when an approval card is active.
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq: 1,
                event: ServerEvent::PermissionRequested {
                    request_id: "r1".to_string(),
                    session_id: "s1".to_string(),
                    tool_name: "Bash".to_string(),
                    summary: "run test".to_string(),
                    detail: "cargo test".to_string(),
                    details: None,
                },
            });
            let approval_screen = render_to_string(&app, 80, 24);
            assert!(
                approval_screen.contains("^Y: once")
                    || approval_screen.contains("Ctrl+Y: allow once"),
                "{approval_screen}"
            );
            assert!(
                approval_screen.contains("^C: detach")
                    || approval_screen.contains("Ctrl+C: detach"),
                "{approval_screen}"
            );

            // Context-sensitive controls when a modal is open.
            app.open_sessions_modal();
            let modal_screen = render_to_string(&app, 80, 24);
            assert!(modal_screen.contains("Esc: close"), "{modal_screen}");
            assert!(modal_screen.contains("Ctrl+C: detach"), "{modal_screen}");
        }
    }

    #[test]
    fn small_terminal_fallback_renders_readably_without_panicking_and_respects_monochrome() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            Theme::monochrome(),
        );
        app.handle_input_char('h');
        app.handle_input_char('i');

        for (w, h) in [(39, 10), (40, 9), (30, 8), (20, 6), (12, 4), (5, 2), (0, 0)] {
            let buf = render_buffer(&app, w, h);
            assert_buffer_monochrome(&buf, &format!("fallback {w}x{h}"));
            let text = buffer_text(&buf);
            if w >= 24 && h >= 6 {
                assert!(
                    text.contains(&format!("{w}x{h}")),
                    "expected current size at {w}x{h}:\n{text}"
                );
                assert!(
                    text.contains(&format!("{MIN_TERMINAL_WIDTH}x{MIN_TERMINAL_HEIGHT}")),
                    "expected minimum size at {w}x{h}:\n{text}"
                );
                assert!(
                    text.contains("Ctrl+C"),
                    "expected detach hint at {w}x{h}:\n{text}"
                );
            }
        }
    }

    #[test]
    fn help_modal_renders_and_scrolls_cleanly_across_sizes_and_monochrome() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            Theme::monochrome(),
        );
        app.open_help_modal();

        for (w, h) in [(120, 30), (80, 24), (40, 10)] {
            let buf = render_buffer(&app, w, h);
            assert_buffer_monochrome(&buf, &format!("help {w}x{h}"));
            let text = buffer_text(&buf);
            assert!(text.contains("Help"), "{w}x{h}:\n{text}");
            assert!(text.contains("Core Controls"), "{w}x{h}:\n{text}");
            assert!(text.contains("Ctrl+C"), "{w}x{h}:\n{text}");
        }

        // Scrolling down at 40x10 reveals lower sections (Slash Commands).
        let _ = render_buffer(&app, 40, 10);
        let mut seen = String::new();
        for _ in 0..app.help_max_scroll.get().saturating_add(1) {
            seen.push_str(&render_to_string(&app, 40, 10));
            app.modal_move_down();
        }
        assert!(seen.contains("/compact"), "{seen}");
        assert!(seen.contains("/mcp"), "{seen}");
    }

    #[test]
    fn resizing_preserves_draft_pending_approval_and_modal_selection() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        for c in "draft with q and ?".chars() {
            app.handle_input_char(c);
        }
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-resize".to_string(),
                session_id: "s1".to_string(),
                tool_name: "Bash".to_string(),
                summary: "run build".to_string(),
                detail: "cargo check".to_string(),
                details: None,
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 2,
            event: ServerEvent::SessionList {
                sessions: (0..4)
                    .map(|i| SessionSummary {
                        account: None,
                        session_id: format!("s{i}"),
                        title: format!("Session {i}"),
                        workspace_root: "/repo".to_string(),
                        autonomy_mode: AutonomyMode::Supervised,
                        active_backend: BackendKind::Claude,
                        model: None,
                        acp_agent: None,
                        reasoning_effort: None,
                        pinned: false,
                        archived: false,
                        last_message_at: 0,
                        created_at: 0,
                        activity: zeal_protocol::SessionActivity::default(),
                    })
                    .collect(),
            },
        });
        app.open_sessions_modal();
        app.modal_move_down();
        app.modal_move_down();
        assert_eq!(app.active_modal(), &ActiveModal::Sessions { selected: 2 });

        let sizes = [
            (120, 30),
            (80, 24),
            (40, 10),
            (30, 8),
            (15, 4),
            (40, 10),
            (120, 30),
            (20, 5),
            (80, 24),
            (120, 30),
        ];
        for (w, h) in sizes {
            let _ = render_buffer(&app, w, h);
            assert_eq!(app.input(), "draft with q and ?", "draft lost at {w}x{h}");
            assert_eq!(
                app.pending_approval().map(|p| p.request_id.as_str()),
                Some("req-resize"),
                "approval lost at {w}x{h}"
            );
            assert_eq!(
                app.active_modal(),
                &ActiveModal::Sessions { selected: 2 },
                "selected session lost at {w}x{h}"
            );
        }
    }

    fn render_with_cursor(
        app: &TuiApp,
        width: u16,
        height: u16,
    ) -> (String, ratatui::layout::Position) {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("create test terminal");
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw frame");
        let cursor = terminal.get_cursor_position().expect("cursor position");
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        (out, cursor)
    }

    #[test]
    fn model_mode_lists_the_models_the_cli_reported() {
        let listed = |id: &str, name: &str| zeal_protocol::AdvertisedModel {
            id: id.to_string(),
            display_name: name.to_string(),
            description: String::new(),
            is_default: false,
            reasoning_efforts: Vec::new(),
            default_reasoning_effort: None,
            input_modalities: Vec::new(),
            context_window_tokens: None,
        };
        let catalog = |backend, catalog| {
            direct(ServerEvent::ProviderModelsUpdated {
                providers: vec![ProviderModels {
                    backend,
                    llm_provider: None,
                    account: None,
                    catalog,
                }],
            })
        };
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.open_model_mode_modal();
        app.apply_event(catalog(
            BackendKind::Claude,
            ModelCatalog::Live {
                models: vec![listed("claude-a", "Claude \u{1b}[31mA")],
            },
        ));
        let choices = app.model_mode_choices();
        let row = choices
            .iter()
            .position(|c| c.model.as_deref() == Some("claude-a"))
            .expect("listed row");
        assert!(!choices[row].label.contains('\u{1b}'), "{choices:?}");
        app.active_modal = ActiveModal::ModelMode { selected: row };

        // A newer list moves the row, and the selection moves with it.
        app.apply_event(catalog(
            BackendKind::Claude,
            ModelCatalog::Stale {
                models: vec![listed("claude-b", "B"), listed("claude-a", "A")],
            },
        ));
        let ActiveModal::ModelMode { selected } = *app.active_modal() else {
            panic!("modal closed");
        };
        let choice = app.model_mode_choices()[selected].clone();
        assert_eq!(choice.model.as_deref(), Some("claude-a"));
        assert!(choice.label.ends_with("(may be out of date)"), "{choice:?}");
        assert!(matches!(
            app.apply_model_mode_choice(selected, false),
            Some(ClientCommand::SetSessionBackend {
                model: Some(ref model),
                reasoning_effort: None,
                ..
            }) if model == "claude-a"
        ));

        // API lists belong to their provider, beside the labelled suggestion.
        app.settings_loaded = true;
        app.provider_keys = vec![ProviderKeyStatus {
            provider: LlmProviderKind::OpenAi,
            source: ApiKeySource::Keychain,
        }];
        app.open_model_mode_modal();
        let native = |app: &TuiApp| {
            app.model_mode_choices()
                .into_iter()
                .filter(|c| c.label.starts_with("Backend: Native ("))
                .map(|c| c.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            native(&app),
            ["Backend: Native (OpenAI — openai/gpt-5.4) (suggested)"]
        );
        app.apply_event(direct(ServerEvent::ProviderModelsUpdated {
            providers: vec![ProviderModels {
                backend: BackendKind::Native,
                llm_provider: Some(LlmProviderKind::OpenAi),
                account: None,
                catalog: ModelCatalog::Live {
                    models: vec![
                        listed("openai/gpt-new", "gpt-new"),
                        listed("openai/gpt-5.4", "gpt-5.4"),
                    ],
                },
            }],
        }));
        assert_eq!(
            native(&app),
            [
                "Backend: Native (OpenAI — openai/gpt-5.4)",
                "Backend: Native (OpenAI — gpt-new)"
            ]
        );
        let row = app
            .model_mode_choices()
            .iter()
            .position(|c| c.model.as_deref() == Some("openai/gpt-new"))
            .expect("API row");
        assert!(matches!(
            app.apply_model_mode_choice(row, false),
            Some(ClientCommand::SetSessionBackend {
                backend: BackendKind::Native,
                model: Some(ref model),
                ..
            }) if model == "openai/gpt-new"
        ));
    }

    #[test]
    fn composer_long_line_wraps_and_scrolls_on_narrow_terminal() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let prompt = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu TAIL_MARKER";
        for c in prompt.chars() {
            app.handle_input_char(c);
        }

        // Minimum normal terminal size (40x14): footer occupies y=13, composer y=7..13, inner y=8..12.
        let (rendered, cursor) = render_with_cursor(&app, 40, 14);
        assert!(
            rendered.contains("TAIL_MARKER"),
            "narrow composer must keep tail text visible:\n{rendered}"
        );
        assert!(
            cursor.x >= 1 && cursor.x < 39,
            "cursor x out of inner bounds: {cursor:?}\n{rendered}"
        );
        assert!(
            cursor.y >= 8 && cursor.y < 12,
            "cursor y out of composer viewport: {cursor:?}\n{rendered}"
        );
        assert!(
            rendered.contains("Prompt ["),
            "scrolled composer should display row indicator:\n{rendered}"
        );

        // Moving home jumps back to the start and scrolls the viewport to reveal line 1.
        app.move_cursor_home();
        let (top_rendered, top_cursor) = render_with_cursor(&app, 40, 14);
        assert!(
            top_rendered.contains("> alpha"),
            "moving home should scroll start of draft into view:\n{top_rendered}"
        );
        assert_eq!(top_cursor.x, 3, "cursor should sit right after '> '");
        assert_eq!(top_cursor.y, 8, "cursor should be on first inner row");

        // Layout also wraps cleanly at sub-minimum width (inner_width = 22).
        let narrow_layout = composer::layout_composer(prompt, prompt.len(), 22);
        assert!(narrow_layout.rows.len() > 4);
        assert!(narrow_layout.cursor_col < 22);
        assert_eq!(narrow_layout.cursor_row, narrow_layout.rows.len() - 1);
    }

    #[test]
    fn composer_multiline_prompt_keeps_active_line_and_cursor_visible() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        for i in 1..=8 {
            if i > 1 {
                app.insert_newline();
            }
            for c in format!("line-{i}").chars() {
                app.handle_input_char(c);
            }
        }

        // Footer occupies y=15, composer occupies y=9..15, last inner row is y=13.
        let (rendered, cursor) = render_with_cursor(&app, 40, 16);
        assert!(rendered.contains("line-8"), "{rendered}");
        assert!(rendered.contains("line-5"), "{rendered}");
        assert!(!rendered.contains("line-1"), "{rendered}");
        assert!(rendered.contains("Prompt [8/8]"), "{rendered}");
        // "  line-8" is 8 cols -> x = 1 + 8.
        assert_eq!(cursor.x, 9, "cursor x mismatch: {cursor:?}\n{rendered}");
        assert_eq!(cursor.y, 13, "cursor y mismatch: {cursor:?}\n{rendered}");
    }

    #[test]
    fn composer_unicode_display_widths_and_grapheme_editing() {
        let layout_cjk = composer::layout_composer("中文テスト", "中文テスト".len(), 40);
        // "> " (2) + 5 full-width chars (10) = 12.
        assert_eq!(layout_cjk.cursor_row, 0);
        assert_eq!(layout_cjk.cursor_col, 12);

        let emoji_input = "a🚀b";
        let layout_emoji = composer::layout_composer(emoji_input, emoji_input.len(), 40);
        // "> " (2) + "a" (1) + "🚀" (2) + "b" (1) = 6.
        assert_eq!(layout_emoji.cursor_row, 0);
        assert_eq!(layout_emoji.cursor_col, 6);

        let combining = "e\u{0301}x";
        let layout_comb = composer::layout_composer(combining, combining.len(), 40);
        // "> " (2) + "é" (width 1) + "x" (1) = 4.
        assert_eq!(layout_comb.cursor_row, 0);
        assert_eq!(layout_comb.cursor_col, 4);

        // Grapheme-aware cursor motion and deletion.
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.handle_paste("e\u{0301}🚀中");
        app.move_cursor_left();
        app.handle_backspace();
        assert_eq!(app.input(), "e\u{0301}中");
        app.move_cursor_home();
        app.handle_delete();
        assert_eq!(app.input(), "中");

        // Wide grapheme inside a 1-column inner width must never loop or exceed bounds.
        let one_col = composer::layout_composer("中文", "中文".len(), 1);
        assert!(one_col.cursor_col < 1);
        assert!(one_col.cursor_row < one_col.rows.len());

        // Tiny terminal dimensions render cleanly via small-terminal fallback without panicking.
        for (w, h) in [(1, 1), (3, 3), (4, 4), (20, 3)] {
            let _ = render_to_string(&app, w, h);
        }
    }

    #[test]
    fn composer_preserves_draft_across_resizes_and_sanitizes_paste() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.handle_paste("first\r\nsecond\t\x1bthird\rline4_END");
        assert_eq!(app.input(), "first\nsecond  third\nline4_END");

        let (wide, wide_cursor) = render_with_cursor(&app, 80, 24);
        assert!(wide.contains("line4_END"), "{wide}");
        assert!(wide_cursor.x >= 1 && wide_cursor.x < 79);
        assert!(wide_cursor.y >= 1 && wide_cursor.y < 22);

        let (narrow, narrow_cursor) = render_with_cursor(&app, 40, 12);
        assert_eq!(app.input(), "first\nsecond  third\nline4_END");
        assert!(narrow.contains("line4_END"), "{narrow}");
        assert!(narrow_cursor.x >= 1 && narrow_cursor.x < 39);
        assert!(narrow_cursor.y >= 1 && narrow_cursor.y < 10);

        // Sub-minimum fallback preserves draft intact.
        let _ = render_with_cursor(&app, 30, 12);
        assert_eq!(app.input(), "first\nsecond  third\nline4_END");

        let (restored, restored_cursor) = render_with_cursor(&app, 100, 30);
        assert_eq!(app.input(), "first\nsecond  third\nline4_END");
        assert!(restored.contains("line4_END"), "{restored}");
        assert!(restored_cursor.x >= 1 && restored_cursor.x < 99);
        assert!(restored_cursor.y >= 1 && restored_cursor.y < 28);
    }

    fn settings_event(
        raw_toml: &str,
        sha256: &str,
        provider_keys: Vec<ProviderKeyStatus>,
        available_backends: Vec<BackendAvailability>,
    ) -> EventEnvelope {
        direct(ServerEvent::SettingsReloaded {
            raw_toml: SecretText::new(raw_toml.to_string()),
            sha256: sha256.to_string(),
            provider_keys,
            available_backends,
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        })
    }

    #[test]
    fn first_launch_offers_codex_without_switching_and_remembers_default_on_d() {
        use crate::{UiAction, handle_terminal_event};
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let available = vec![
            BackendAvailability {
                backend: BackendKind::Claude,
                acp_agent: None,
                available: false,
            },
            BackendAvailability {
                backend: BackendKind::Codex,
                acp_agent: None,
                available: true,
            },
        ];
        let keys = vec![
            ProviderKeyStatus {
                provider: LlmProviderKind::Anthropic,
                source: ApiKeySource::None,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::OpenAi,
                source: ApiKeySource::None,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::Gemini,
                source: ApiKeySource::None,
            },
        ];
        app.apply_event(settings_event("", "sha-empty", keys, available));

        // Never silently switch to another backend.
        assert_eq!(app.active_backend(), BackendKind::Claude);
        let ActiveModal::ModelMode { selected } = *app.active_modal() else {
            panic!(
                "expected ModelMode guidance modal, got {:?}",
                app.active_modal()
            );
        };
        assert_eq!(
            app.model_mode_choices()[selected].option,
            ModelModeOption::SetBackend(BackendKind::Codex)
        );
        let rendered = render_to_string(&app, 100, 30);
        assert!(rendered.contains("Codex CLI"), "{rendered}");
        assert!(rendered.contains("[available]"), "{rendered}");
        assert!(rendered.contains("[unavailable]"), "{rendered}");

        // A signed-out CLI says so and stays selectable.
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::ProviderHealthUpdated {
                providers: vec![zeal_protocol::ProviderHealthEntry {
                    backend: BackendKind::Codex,
                    acp_agent: None,
                    llm_provider: None,
                    detail: None,
                    status: zeal_protocol::ProviderHealthStatus::Ready,
                    sign_in: Some(CliSignIn::SignedOut),
                    cli_version: None,
                    sign_in_checking: false,
                    setup: None,
                    accounts: Vec::new(),
                    named_accounts: Vec::new(),
                    last_checked_at: 1,
                }],
            },
        });
        let rendered = render_to_string(&app, 80, 24);
        assert!(rendered.contains("[signed out]"), "{rendered}");

        // Pressing `d` switches this session AND persists `[routing] default_backend = "codex"`.
        let action = handle_terminal_event(
            &mut app,
            crossterm::event::Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('d'),
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )),
        );
        assert_eq!(
            action,
            UiAction::SendCommand(ClientCommand::SetSessionBackend {
                session_id: "s1".to_string(),
                backend: BackendKind::Codex,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            })
        );
        let outbox = app.take_commands();
        assert_eq!(outbox.len(), 1);
        match &outbox[0] {
            ClientCommand::UpdateSettings {
                raw_toml,
                expected_sha256,
            } => {
                assert_eq!(expected_sha256.as_deref(), Some("sha-empty"));
                let parsed = ZealConfig::parse(Path::new("config.toml"), raw_toml.expose())
                    .expect("valid updated config");
                assert_eq!(parsed.routing.default_backend, Some(BackendKind::Codex));
            }
            other => panic!("expected UpdateSettings, got {other:?}"),
        }
    }

    #[test]
    fn first_launch_offers_native_openai_model_when_only_openai_key_exists() {
        use crate::{UiAction, handle_terminal_event};
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let available = vec![
            BackendAvailability {
                backend: BackendKind::Claude,
                acp_agent: None,
                available: false,
            },
            BackendAvailability {
                backend: BackendKind::Codex,
                acp_agent: None,
                available: false,
            },
        ];
        let keys = vec![
            ProviderKeyStatus {
                provider: LlmProviderKind::Anthropic,
                source: ApiKeySource::None,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::OpenAi,
                source: ApiKeySource::Keychain,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::Gemini,
                source: ApiKeySource::None,
            },
        ];
        app.apply_event(settings_event("", "sha-oai", keys, available));

        assert_eq!(app.active_backend(), BackendKind::Claude);
        let ActiveModal::ModelMode { selected } = *app.active_modal() else {
            panic!(
                "expected ModelMode guidance modal, got {:?}",
                app.active_modal()
            );
        };
        assert_eq!(
            app.model_mode_choices()[selected].model.as_deref(),
            Some("openai/gpt-5.4")
        );

        let action = handle_terminal_event(
            &mut app,
            crossterm::event::Event::Key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::NONE,
                KeyEventKind::Press,
            )),
        );
        assert_eq!(
            action,
            UiAction::SendCommand(ClientCommand::SetSessionBackend {
                session_id: "s1".to_string(),
                backend: BackendKind::Native,
                model: Some("openai/gpt-5.4".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            })
        );
        assert!(app.take_commands().is_empty());
    }

    #[test]
    fn first_launch_with_no_providers_shows_setup_guidance_without_modal() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let available = vec![
            BackendAvailability {
                backend: BackendKind::Claude,
                acp_agent: None,
                available: false,
            },
            BackendAvailability {
                backend: BackendKind::Codex,
                acp_agent: None,
                available: false,
            },
        ];
        let keys = vec![
            ProviderKeyStatus {
                provider: LlmProviderKind::Anthropic,
                source: ApiKeySource::None,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::OpenAi,
                source: ApiKeySource::None,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::Gemini,
                source: ApiKeySource::None,
            },
        ];
        app.apply_event(settings_event("", "sha-none", keys, available));

        assert_eq!(app.active_modal(), &ActiveModal::None);
        assert_eq!(app.active_backend(), BackendKind::Claude);
        let rendered = render_to_string(&app, 120, 30);
        assert!(rendered.contains("zeal auth set-key"), "{rendered}");
        assert!(rendered.contains("ANTHROPIC_API_KEY"), "{rendered}");
        assert!(rendered.contains("zeal health"), "{rendered}");
        assert!(rendered.contains("zeal --backend"), "{rendered}");
    }

    #[test]
    fn a_turned_off_default_is_marked_and_not_switched_to() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let available = [BackendKind::Claude, BackendKind::Codex]
            .map(|backend| BackendAvailability {
                backend,
                acp_agent: None,
                available: true,
            })
            .to_vec();
        let raw = "[providers]\ndisabled = [\"claude\"]\n";
        app.apply_event(settings_event(raw, "sha", Vec::new(), available));

        let rendered = render_to_string(&app, 120, 30);
        assert!(rendered.contains("turned off for new chats"), "{rendered}");
        assert!(rendered.contains("Claude Code (off)"), "{rendered}");
        assert!(
            app.switch_backend_command(BackendKind::Claude, None, None, false)
                .is_none()
        );
        assert!(
            app.switch_backend_command(BackendKind::Codex, None, None, false)
                .is_some()
        );
    }

    #[test]
    fn backend_native_says_which_api_replaces_a_turned_off_default() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let raw = "[providers]\ndisabled = [\"native/anthropic\"]\n";
        let switch =
            |app: &mut TuiApp| app.switch_backend_command(BackendKind::Native, None, None, false);
        app.apply_event(settings_event(raw, "sha", Vec::new(), Vec::new()));
        assert!(switch(&mut app).is_none());
        let rendered = render_to_string(&app, 160, 30);
        assert!(
            rendered.contains("no other direct API has a key"),
            "{rendered}"
        );

        let keys = vec![ProviderKeyStatus {
            provider: LlmProviderKind::OpenAi,
            source: ApiKeySource::Keychain,
        }];
        app.apply_event(settings_event(raw, "sha", keys, Vec::new()));
        assert!(switch(&mut app).is_some());
        let rendered = render_to_string(&app, 160, 30);
        assert!(rendered.contains("turned off, so this uses"), "{rendered}");
    }

    #[test]
    fn explicit_backend_or_saved_default_skips_claude_unavailable_guidance() {
        let available = vec![
            BackendAvailability {
                backend: BackendKind::Claude,
                acp_agent: None,
                available: false,
            },
            BackendAvailability {
                backend: BackendKind::Codex,
                acp_agent: None,
                available: true,
            },
        ];

        // Explicit --backend skips guidance.
        let mut explicit_app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        explicit_app.set_explicit_backend(true);
        explicit_app.set_initial_session_backend(Some(BackendKind::Codex), None, None);
        explicit_app.apply_event(settings_event("", "sha-1", Vec::new(), available.clone()));
        assert_eq!(explicit_app.active_modal(), &ActiveModal::None);
        assert_eq!(explicit_app.active_backend(), BackendKind::Codex);

        // Saved [routing] default_backend = "codex" skips guidance without nagging.
        let mut saved_app = TuiApp::new(ConnectionMode::Daemon, Some("s2".to_string()));
        saved_app.apply_event(settings_event(
            "[routing]\ndefault_backend = \"codex\"\n",
            "sha-2",
            Vec::new(),
            available,
        ));
        assert_eq!(saved_app.active_modal(), &ActiveModal::None);
        assert_eq!(saved_app.active_backend(), BackendKind::Codex);
    }

    #[test]
    fn turn_summary_renders_casual_single_line_and_coding_explicit_status() {
        use zeal_protocol::{
            ChangeFileKind, TurnChangedFile, TurnChangesScope, TurnChangesSummary, TurnCheckEntry,
            TurnCheckKind, TurnCheckOutcome, TurnCheckSource, TurnOutcome, TurnPullRequestRef,
            TurnPullRequestSource, TurnSummary, TurnUsageSummary,
        };

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::TurnSummary {
                summary: Box::new(TurnSummary {
                    turn_seq: 1,
                    outcome: TurnOutcome::Completed,
                    reason: None,
                    elapsed_ms: Some(1_800),
                    usage: TurnUsageSummary {
                        input_tokens: Some(1_000),
                        cached_tokens: None,
                        output_tokens: Some(400),
                        cost_micros: None,
                        incomplete: false,
                    },
                    mutating_tool_calls: 0,
                    changes: TurnChangesSummary::empty_turn_delta(),
                    checks: Vec::new(),
                    checkpoint_id: None,
                    pre_shell_checkpoint_ids: Vec::new(),
                    checkpoint_failed: None,
                    pull_requests: Vec::new(),
                    models: Vec::new(),
                }),
            },
        });
        let casual_lines: Vec<String> = app
            .build_transcript_lines()
            .into_iter()
            .map(|l| l.to_string())
            .collect();
        assert_eq!(casual_lines.len(), 1);
        assert!(casual_lines[0].contains("1.8s"));
        assert!(casual_lines[0].contains("1.4k tok"));
        assert!(!casual_lines[0].contains("NOT RUN"));

        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 2,
            event: ServerEvent::TurnSummary {
                summary: Box::new(TurnSummary {
                    turn_seq: 2,
                    outcome: TurnOutcome::Completed,
                    reason: None,
                    elapsed_ms: Some(14_200),
                    usage: TurnUsageSummary {
                        input_tokens: Some(12_000),
                        cached_tokens: Some(4_000),
                        output_tokens: Some(2_400),
                        cost_micros: Some(60_000),
                        incomplete: false,
                    },
                    mutating_tool_calls: 2,
                    changes: TurnChangesSummary {
                        scope: TurnChangesScope::TurnDelta,
                        files: vec![TurnChangedFile {
                            path: "src/lib.rs".to_string(),
                            old_path: None,
                            kind: ChangeFileKind::Modified,
                            added_lines: Some(12),
                            removed_lines: Some(3),
                            unavailable: None,
                        }],
                        total_files: 1,
                        total_added: 12,
                        total_removed: 3,
                        partial: false,
                    },
                    checks: vec![
                        TurnCheckEntry {
                            kind: TurnCheckKind::Build,
                            outcome: TurnCheckOutcome::Passed,
                            source: TurnCheckSource::Shell,
                            label: "cargo build".to_string(),
                            stale: false,
                        },
                        TurnCheckEntry {
                            kind: TurnCheckKind::Test,
                            outcome: TurnCheckOutcome::Failed,
                            source: TurnCheckSource::Shell,
                            label: "cargo test".to_string(),
                            stale: false,
                        },
                    ],
                    checkpoint_id: Some("cp_1234abcd".to_string()),
                    pre_shell_checkpoint_ids: Vec::new(),
                    checkpoint_failed: None,
                    pull_requests: vec![TurnPullRequestRef {
                        owner: "Acme".to_string(),
                        repo: "Zeal".to_string(),
                        number: 99,
                        title: None,
                        state: None,
                        source: TurnPullRequestSource::Linked,
                    }],
                    models: Vec::new(),
                }),
            },
        });
        let all_text = app
            .build_transcript_lines()
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_text.contains("Turn [Completed]"));
        assert!(all_text.contains("1 file (+12 -3)"));
        assert!(all_text.contains("build PASS · lint NOT RUN · test FAIL (cargo test)"));
        assert!(all_text.contains("Checkpoint: cp_1234abcd [/rewind]"));
        assert!(all_text.contains("PR: Acme/Zeal#99 (Linked)"));
    }

    #[test]
    fn status_bar_names_the_model_only_when_it_is_known() {
        use zeal_protocol::ModelReport;

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        // Default Claude, no report -> claude/default
        assert_eq!(app.status_backend_label(), "claude/default");

        // Default confirmed -> claude/<model> (default)
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 2,
            event: ServerEvent::ModelReported {
                report: ModelReport {
                    turn_seq: 1,
                    backend: BackendKind::Claude,
                    requested: None,
                    model: "claude-opus-4-8".to_string(),
                },
            },
        });
        assert_eq!(
            app.status_backend_label(),
            "claude/claude-opus-4-8 (default)"
        );

        // Explicit Codex model -> codex/gpt-5.4
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 3,
            event: ServerEvent::SessionUpdated {
                account: None,
                session_id: "s1".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Codex,
                model: Some("gpt-5.4".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
        });
        assert_eq!(app.status_backend_label(), "codex/gpt-5.4");

        // AnsweredBy -> claude/opus → claude-opus-4-8
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 4,
            event: ServerEvent::SessionUpdated {
                account: None,
                session_id: "s1".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Claude,
                model: Some("opus".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 5,
            event: ServerEvent::ModelReported {
                report: ModelReport {
                    turn_seq: 4,
                    backend: BackendKind::Claude,
                    requested: Some("opus".to_string()),
                    model: "claude-opus-4-8".to_string(),
                },
            },
        });
        assert_eq!(app.status_backend_label(), "claude/opus → claude-opus-4-8");

        // Escape sequence in reported ID must be neutralized.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 6,
            event: ServerEvent::ModelReported {
                report: ModelReport {
                    turn_seq: 4,
                    backend: BackendKind::Claude,
                    requested: Some("opus".to_string()),
                    model: "bad\x1b[31m-id".to_string(),
                },
            },
        });
        assert!(!app.status_backend_label().contains('\x1b'));

        // Session switch clears previous session's model and report.
        app.reset_for_session(Some("s2".to_string()));
        assert_eq!(app.model, None);
        assert_eq!(app.model_report, None);

        // SessionList on resume populates stored model & backend for the active session.
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::SessionList {
                sessions: vec![SessionSummary {
                    account: None,
                    session_id: "s2".to_string(),
                    title: "Resumed".to_string(),
                    workspace_root: "C:\\repo".to_string(),
                    autonomy_mode: AutonomyMode::Supervised,
                    active_backend: BackendKind::Codex,
                    model: Some("my-custom-codex".to_string()),
                    acp_agent: None,
                    reasoning_effort: None,
                    pinned: false,
                    archived: false,
                    last_message_at: 1,
                    created_at: 1,
                    activity: zeal_protocol::SessionActivity::default(),
                }],
            },
        });
        assert_eq!(app.status_backend_label(), "codex/my-custom-codex");

        // Native without explicit model shows native/default until settings load, then
        // native/<config default> (default).
        app.active_backend = BackendKind::Native;
        app.model = None;
        assert_eq!(app.status_backend_label(), "native/default");
        app.settings_raw_toml = Some(SecretText::new(
            "[llm]\ndefault_model = \"openai/gpt-5.4\"\n".to_string(),
        ));
        app.settings_loaded = true;
        assert_eq!(
            app.status_backend_label(),
            "native/openai/gpt-5.4 (default)"
        );

        // ACP shows acp/<agent>.
        app.active_backend = BackendKind::Acp;
        app.acp_agent = Some("agy".to_string());
        assert_eq!(app.status_backend_label(), "acp/agy");
    }

    #[test]
    fn a_chat_on_an_account_shows_it_and_stays_on_it() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(live(ServerEvent::SessionUpdated {
            session_id: "s1".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            reasoning_effort: Some("high".to_string()),
            account: Some("work-folder".to_string()),
        }));
        assert_eq!(app.status_backend_label(), "claude/default @ work-folder");
        // A handoff keeps the account only on the same agent.
        assert_eq!(
            app.account_for(BackendKind::Claude).as_deref(),
            Some("work-folder")
        );
        assert_eq!(app.account_for(BackendKind::Codex), None);

        // `/account` switches only when asked, and resolves names to folders.
        // Account folders must be absolute on the platform running the test.
        let folder = if cfg!(windows) {
            "C:\\accounts\\work"
        } else {
            "/accounts/work"
        };
        app.settings_raw_toml = Some(SecretText::new(format!(
            "[accounts.claude]\nWork = '{folder}'\n"
        )));
        assert_eq!(
            app.run_account_command(AccountCommand::Switch("Nope".to_string())),
            None
        );
        assert!(matches!(
            app.run_account_command(AccountCommand::Switch("Work".to_string())),
            Some(ClientCommand::SwitchBackend {
                target_account: Some(dir),
                target_reasoning_effort: Some(effort),
                ..
            }) if dir == folder && effort == "high"
        ));
        // Another agent gets the effort only if a model of it lists it.
        assert_eq!(app.effort_for(BackendKind::Codex, None, None), None);
        app.provider_models = vec![ProviderModels {
            backend: BackendKind::Codex,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![AdvertisedModel {
                    id: "m".to_string(),
                    display_name: "M".to_string(),
                    description: String::new(),
                    is_default: true,
                    reasoning_efforts: vec!["high".to_string()],
                    default_reasoning_effort: None,
                    input_modalities: Vec::new(),
                    context_window_tokens: None,
                }],
            },
        }];
        assert!(matches!(
            app.switch_backend_command(BackendKind::Codex, None, None, false),
            Some(ClientCommand::SetSessionBackend { reasoning_effort: Some(effort), .. })
                if effort == "high"
        ));
        assert_eq!(
            app.effort_for(BackendKind::Codex, Some("other"), None),
            None
        );
        assert!(matches!(
            app.run_account_command(AccountCommand::Switch("default".to_string())),
            Some(ClientCommand::SwitchBackend {
                target_account: None,
                ..
            })
        ));
        assert!(matches!(
            app.run_account_command(AccountCommand::Remove {
                backend: BackendKind::Claude,
                name: "Work".to_string(),
            }),
            Some(ClientCommand::UpdateSettings { raw_toml, .. })
                if !raw_toml.expose().contains("Work")
        ));

        // Accounts named like a subcommand can still be selected.
        for name in ["add", "remove"] {
            assert_eq!(
                crate::slash::parse(&format!("/account {name}"), "s1", BackendKind::Claude),
                crate::slash::SlashInput::Account(AccountCommand::Switch(name.to_string()))
            );
        }

        // A failed sign-in names the chat's account, not the default one.
        app.account = Some(folder.to_string());
        let failed = FailedTurn {
            turn_seq: 1,
            kind: TurnFailureKind::Auth,
            reason: "expired".to_string(),
            hint: None,
            reset_at_unix: None,
            has_partial_output: false,
            had_side_effects: false,
            ambiguous_tools: false,
            affected_tools: Vec::new(),
        };
        let mut lines = Vec::new();
        app.push_recovery_lines(&failed, true, &mut lines);
        assert!(
            lines
                .iter()
                .any(|line| line.to_string().contains("/login claude Work: sign in"))
        );

        // Its sign-in must not take over the panel of another account's running one.
        app.apply_event(live(ServerEvent::ProviderLoginUpdated {
            status: zeal_protocol::ProviderLoginStatus {
                login_id: "a".to_string(),
                backend: BackendKind::Claude,
                account: None,
                action: zeal_protocol::ProviderLoginAction::SignIn,
                method: zeal_protocol::ProviderLoginMethod::Browser,
                phase: zeal_protocol::ProviderLoginPhase::Starting,
                terminal_command: String::new(),
            },
        }));
        let work = app
            .account_named(BackendKind::Claude, Some("Work"))
            .expect("known");
        assert!(app.login_runs_for_another_account(BackendKind::Claude, work.as_ref()));
        assert!(!app.login_runs_for_another_account(BackendKind::Claude, None));
    }

    #[test]
    fn reselecting_the_active_backend_keeps_a_custom_model() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.active_backend = BackendKind::Claude;
        app.model = Some("my-org/custom-claude".to_string());

        let choices = app.model_mode_choices();
        let claude_rows: Vec<_> = choices
            .iter()
            .filter(|c| c.option == ModelModeOption::SetBackend(BackendKind::Claude))
            .collect();
        assert_eq!(claude_rows.len(), 2);
        assert!(claude_rows[0].is_active);
        assert_eq!(
            claude_rows[0].label,
            "Backend: Claude Code (my-org/custom-claude)"
        );
        assert_eq!(
            claude_rows[0].model.as_deref(),
            Some("my-org/custom-claude")
        );
        assert!(!claude_rows[1].is_active);
        assert_eq!(
            claude_rows[1].label,
            "Backend: Claude Code (provider default)"
        );
        assert_eq!(claude_rows[1].model, None);

        // Native with a non-canonical custom model adds an active row and leaves canonical inactive.
        app.active_backend = BackendKind::Native;
        app.model = Some("anthropic/my-custom-native".to_string());
        app.settings_loaded = true;
        app.provider_keys = vec![ProviderKeyStatus {
            provider: LlmProviderKind::Anthropic,
            source: ApiKeySource::Keychain,
        }];
        let native_choices: Vec<_> = app
            .model_mode_choices()
            .into_iter()
            .filter(|c| c.option == ModelModeOption::SetBackend(BackendKind::Native))
            .collect();
        assert_eq!(native_choices.len(), 2);
        assert!(native_choices[0].is_active);
        assert_eq!(
            native_choices[0].model.as_deref(),
            Some("anthropic/my-custom-native")
        );
        assert!(!native_choices[1].is_active);

        // A custom config default is the active row and selecting it sends no model.
        app.model = None;
        app.settings_raw_toml = Some(SecretText::new(
            "[llm]\ndefault_model = \"anthropic/my-custom-default\"\n".to_string(),
        ));
        let choices = app.model_mode_choices();
        let row = choices.iter().position(|c| {
            c.option == ModelModeOption::SetBackend(BackendKind::Native) && c.is_active
        });
        let row = row.expect("an active native row");
        assert!(choices[row].label.contains("anthropic/my-custom-default"));
        assert_eq!(choices[row].model, None);
        assert_eq!(
            app.apply_model_mode_choice(row, true),
            Some(ClientCommand::SetSessionBackend {
                session_id: "s1".to_string(),
                backend: BackendKind::Native,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            })
        );
        let saved = app.take_commands();
        assert!(matches!(
            &saved[..],
            [ClientCommand::UpdateSettings { raw_toml, .. }]
                if raw_toml.expose().contains("anthropic/my-custom-default")
        ));

        // A canonical default without the provider prefix adds no extra row.
        app.settings_raw_toml = Some(SecretText::new(
            "[llm]\ndefault_model = \"claude-sonnet-4-6\"\n".to_string(),
        ));
        let native_choices: Vec<_> = app
            .model_mode_choices()
            .into_iter()
            .filter(|c| c.option == ModelModeOption::SetBackend(BackendKind::Native))
            .collect();
        assert_eq!(native_choices.len(), 1);
        assert!(native_choices[0].is_active);
    }

    #[test]
    fn a_model_report_does_not_split_the_streaming_reply() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        for (seq, event) in [
            ServerEvent::TokenDelta {
                text: "Hel".to_string(),
            },
            ServerEvent::ModelReported {
                report: zeal_protocol::ModelReport {
                    turn_seq: 1,
                    backend: BackendKind::Claude,
                    requested: None,
                    model: "claude-opus-4-8".to_string(),
                },
            },
            ServerEvent::TokenDelta {
                text: "lo".to_string(),
            },
        ]
        .into_iter()
        .enumerate()
        {
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq: seq as u64 + 1,
                event,
            });
        }
        assert_eq!(app.items, [TranscriptItem::Assistant("Hello".to_string())]);
    }
}
