//! Headless-testable UI state reducer for `zeal-gui`.

use crate::about::BuildInfo;
use crate::actions::{InputFocus, KeyTarget, PendingConfirmation, sanitize_untrusted_text};
use crate::activity_model::{
    SessionPlanState, SessionTurnOutcome, backend_display_label, first_line_preview,
};
use crate::browser_model::{AddressEntry, BrowserSubTab, key_to_input, parse_address};
use crate::connections::{ConnectionsHubState, HubConfirmation, HubFocus, HubOrigin};
use crate::markdown::{MarkdownBlock, markdown_links, parse_streaming_markdown};
use crate::models::{
    ModelSpec, ProviderBrand, ProviderGroup, ReasoningLevel, effective_reasoning_level,
    model_matches_active, resolve_active_model, visible_provider_groups,
};
use crate::palette::CommandPaletteState;
use crate::projects::ProjectsPage;
use crate::provider_login::{ProviderLoginState, cli_sign_in_label};
use crate::right_pane::{
    ChangesViewState, LeftPaneState, RightPaneState, RightPaneTab, normalize_workspace_key,
    session_activity_ts,
};
use crate::settings_model::{GitPreferences, SettingsFocus, SettingsSection, SettingsViewState};
use crate::shortcuts::{Movement, Preset, Shortcuts, movement_for};
use crate::terminal_model::TerminalScreen;
use crate::theme::{
    GuiAppearance, SurfaceStyle, ThemeMode, ThemePreference, ThemePreset, ThemeTokens, UiDensity,
};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
use unicode_segmentation::GraphemeCursor;
use zeal_core::config::{
    LinkTarget, ReviewComparison, set_default_backend_toml, set_setup_status_toml,
};
use zeal_core::{
    AppearanceConfig, ProviderId, disable_notes, provider_rows, set_provider_enabled_toml,
};
use zeal_protocol::ProviderKeyStatus;
use zeal_protocol::TurnFailureKind;
use zeal_protocol::recovery::{QueuedMessages, continue_prompt};
use zeal_protocol::{
    ApiKeySource, AutonomyMode, BackendAvailability, BackendKind, BrowserInput, BrowserMouseKind,
    BrowserPhase, CheckoutMode, CheckpointKind, CliSignIn, ClientCommand, ConnectionKey,
    EventEnvelope, HookStage, LlmProviderKind, MemoryChange, MentionSuggestion,
    MentionSuggestionKind, PermissionDecision, ProjectConfigFile, ProviderHealthEntry,
    ProviderHealthStatus, PullChecksState, RepoPullDiscovery, ServerEvent, SessionActivity,
    SessionSearchMatch, SessionSummary, SetupStatus, TaskStatus, UpdateState, WorkspaceTrustState,
    WorktreeStatus, WorktreeSummary,
};

/// Duration of the brief subtle highlight on a revealed main-transcript message.
pub const SOURCE_HIGHLIGHT_DURATION: Duration = Duration::from_millis(1600);

/// Default number of output lines shown inline when a tool call is expanded.
const DEFAULT_INLINE_TOOL_LINES: usize = 8;

/// Local line-expansion step when clicking "Show more".
const SHOW_MORE_TOOL_LINES_STEP: usize = 24;

/// Maximum buffered tool output retained per activity row in memory (matches core hard cap).
const MAX_TOOL_OUTPUT_BYTES: usize = 256 * 1024;

/// What a click on a web link does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebLinkAction {
    /// Opens it in the system browser.
    System(String),
    /// Opens it in the Browser tab of the chat.
    Embedded(ClientCommand),
    Refused(&'static str),
}

/// Visual category badge for a tool activity row inside a collapsible group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolRowKind {
    Read,
    Search,
    Edit,
    Run,
    Plugin,
    Subagent,
    Other,
}

impl ToolRowKind {
    /// Classifies a tool name reported by a backend into a compact row kind.
    /// Checks MCP/plugin prefixes first and uses word-boundary matching so names
    /// like `cross_review`, `thread_status`, or `mcp__github__read_issue` are
    /// classified accurately.
    #[must_use]
    pub fn from_tool_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("mcp__") || has_word(&lower, "plugin") {
            return Self::Plugin;
        }
        if has_word(&lower, "subagent")
            || has_word(&lower, "agent")
            || has_word(&lower, "spawn")
            || has_word(&lower, "task")
        {
            return Self::Subagent;
        }
        if has_word(&lower, "edit")
            || has_word(&lower, "write")
            || has_word(&lower, "patch")
            || lower == "apply_patch"
            || lower == "filechange"
            || lower == "create_file"
            || lower == "delete_file"
        {
            return Self::Edit;
        }
        if has_word(&lower, "read")
            || has_word(&lower, "view")
            || has_word(&lower, "outline")
            || has_word(&lower, "cat")
        {
            return Self::Read;
        }
        if has_word(&lower, "search")
            || has_word(&lower, "grep")
            || has_word(&lower, "glob")
            || lower == "list_files"
            || has_word(&lower, "find")
            || has_word(&lower, "symbol")
        {
            return Self::Search;
        }
        if has_word(&lower, "bash")
            || has_word(&lower, "shell")
            || has_word(&lower, "exec")
            || has_word(&lower, "command")
            || has_word(&lower, "run")
            || has_word(&lower, "terminal")
        {
            return Self::Run;
        }
        Self::Other
    }

    /// Short pill label rendered next to the tool activity row.
    #[must_use]
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Search => "Search",
            Self::Edit => "Edit",
            Self::Run => "Run",
            Self::Plugin => "Plugin",
            Self::Subagent => "Subagent",
            Self::Other => "Tool",
        }
    }

    /// Returns `true` for routine read-only exploration calls eligible for clustering.
    #[must_use]
    pub const fn is_exploration(self) -> bool {
        matches!(self, Self::Read | Self::Search)
    }

    /// Present-participle verb used in live running summaries.
    #[must_use]
    pub const fn running_verb(self) -> &'static str {
        match self {
            Self::Read => "Reading",
            Self::Search => "Searching",
            Self::Edit => "Editing",
            Self::Run => "Running",
            Self::Plugin => "Calling",
            Self::Subagent => "Running",
            Self::Other => "Running",
        }
    }
}

/// Correlation metadata for an in-flight workspace file list/read request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingFileRequest {
    session_id: String,
    tab_id: Option<u64>,
    generation: u64,
}

fn has_word(lower: &str, needle: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word == needle)
}

/// Formats a millisecond duration compactly (`"42ms"`, `"1.8s"`, `"1m 12s"`).
#[must_use]
pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", (ms as f64) / 1000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// Formats a byte count compactly (`"512 B"`, `"4.0 KiB"`, `"1.2 MiB"`).
#[must_use]
pub fn format_bytes_compact(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", (bytes as f64) / 1024.0)
    } else {
        format!("{:.1} MiB", (bytes as f64) / (1024.0 * 1024.0))
    }
}

fn elide_middle(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars || max_chars < 6 {
        return s.to_string();
    }
    let head = (max_chars - 1) / 2;
    let tail = max_chars - 1 - head;
    let mut out = String::with_capacity(s.len());
    for ch in &chars[..head] {
        out.push(*ch);
    }
    out.push('…');
    for ch in &chars[chars.len() - tail..] {
        out.push(*ch);
    }
    out
}

/// One tool execution row grouped inside a [`ToolActivityGroup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityItem {
    pub call_id: String,
    pub kind: ToolRowKind,
    pub tool_name: String,
    /// Immutable primary target (path, command, or search query) from `ToolCallStarted`.
    pub target: String,
    /// Optional expanded detail (e.g. multiline command, cwd, or full path range).
    pub detail: Option<String>,
    /// Concise outcome summary from `ToolCallCompleted` (never clobbers `target`).
    pub result_summary: Option<String>,
    pub status: zeal_protocol::ToolCallStatus,
    pub duration_ms: Option<u64>,
    pub output: String,
    pub total_output_bytes: u64,
    pub truncated_at_capture: bool,
    pub has_more_output: bool,
    pub loading_more: bool,
    pub expanded: bool,
    pub inline_lines_shown: usize,
}

impl ToolActivityItem {
    #[must_use]
    pub const fn is_error(&self) -> bool {
        matches!(
            self.status,
            zeal_protocol::ToolCallStatus::Failed | zeal_protocol::ToolCallStatus::Denied
        )
    }

    #[must_use]
    pub const fn is_completed(&self) -> bool {
        !matches!(self.status, zeal_protocol::ToolCallStatus::Running)
    }

    #[must_use]
    pub const fn status_label(&self) -> &'static str {
        match self.status {
            zeal_protocol::ToolCallStatus::Running => "Running",
            zeal_protocol::ToolCallStatus::Completed => "Completed",
            zeal_protocol::ToolCallStatus::Cancelled => "Cancelled",
            zeal_protocol::ToolCallStatus::Denied => "Denied",
            zeal_protocol::ToolCallStatus::Failed => "Failed",
        }
    }

    #[must_use]
    pub fn formatted_duration(&self) -> Option<String> {
        self.duration_ms.map(format_duration_ms)
    }

    #[must_use]
    pub fn output_line_count(&self) -> usize {
        if self.output.is_empty() {
            0
        } else {
            self.output.lines().count()
        }
    }

    #[must_use]
    pub fn is_output_truncated(&self) -> bool {
        self.truncated_at_capture
            || self.has_more_output
            || self.output_line_count() > self.inline_lines_shown
    }
}

/// Display entry inside an expanded [`ToolActivityGroup`], clustering consecutive
/// routine exploration calls (`>= 3` completed `Read`/`Search` calls with no errors).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolDisplayEntry {
    Single(usize),
    ExplorationCluster {
        start_idx: usize,
        indices: Vec<usize>,
        read_count: usize,
        search_count: usize,
    },
}

/// Contiguous run of tool calls rendered as a calm single-line live summary by default,
/// with two-level disclosure (group -> individual calls) and inline actionable errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityGroup {
    pub items: Vec<ToolActivityItem>,
    pub expanded: bool,
    /// Explicit user toggle preserved across subsequent streaming deltas.
    pub user_expanded: Option<bool>,
    /// Start indices of exploration clusters the user expanded inside this group.
    pub expanded_exploration_clusters: std::collections::HashSet<usize>,
}

impl ToolActivityGroup {
    /// Human-readable summary shown in the disclosure header, leading with the live
    /// operation while running and concise counts + error/denial/cancel cues when settled.
    #[must_use]
    pub fn summary_label(&self) -> String {
        let mut ran = 0usize;
        let mut read = 0usize;
        let mut searched = 0usize;
        let mut edited = 0usize;
        let mut plugins = 0usize;
        let mut subagents = 0usize;
        let mut other = 0usize;
        let mut failed = 0usize;
        let mut denied = 0usize;
        let mut cancelled = 0usize;
        let mut running_item: Option<&ToolActivityItem> = None;

        for item in &self.items {
            match item.status {
                zeal_protocol::ToolCallStatus::Running => running_item = Some(item),
                zeal_protocol::ToolCallStatus::Failed => failed += 1,
                zeal_protocol::ToolCallStatus::Denied => denied += 1,
                zeal_protocol::ToolCallStatus::Cancelled => cancelled += 1,
                zeal_protocol::ToolCallStatus::Completed => {}
            }
            if item.status != zeal_protocol::ToolCallStatus::Running {
                match item.kind {
                    ToolRowKind::Run => ran += 1,
                    ToolRowKind::Read => read += 1,
                    ToolRowKind::Search => searched += 1,
                    ToolRowKind::Edit => edited += 1,
                    ToolRowKind::Plugin => plugins += 1,
                    ToolRowKind::Subagent => subagents += 1,
                    ToolRowKind::Other => other += 1,
                }
            }
        }

        let mut parts = Vec::new();
        if let Some(active) = running_item {
            let verb = active.kind.running_verb();
            let target = if active.target.is_empty() {
                active.tool_name.clone()
            } else {
                elide_middle(&active.target, 48)
            };
            parts.push(format!("{verb} {target}…"));
        }
        if read > 0 {
            let noun = if read == 1 { "file" } else { "files" };
            parts.push(format!("Read {read} {noun}"));
        }
        if searched > 0 {
            let noun = if searched == 1 { "search" } else { "searches" };
            parts.push(format!("{searched} {noun}"));
        }
        if edited > 0 {
            let noun = if edited == 1 { "file" } else { "files" };
            let prefix = if parts.is_empty() { "Edited" } else { "edited" };
            parts.push(format!("{prefix} {edited} {noun}"));
        }
        if ran > 0 {
            let noun = if ran == 1 { "command" } else { "commands" };
            let prefix = if parts.is_empty() { "Ran" } else { "ran" };
            parts.push(format!("{prefix} {ran} {noun}"));
        }
        if plugins > 0 {
            let noun = if plugins == 1 {
                "plugin call"
            } else {
                "plugin calls"
            };
            parts.push(format!("{plugins} {noun}"));
        }
        if subagents > 0 {
            let noun = if subagents == 1 {
                "subagent"
            } else {
                "subagents"
            };
            parts.push(format!("{subagents} {noun}"));
        }
        if other > 0 {
            let noun = if other == 1 { "tool" } else { "tools" };
            parts.push(format!("{other} {noun}"));
        }
        if failed > 0 {
            parts.push(format!("{failed} failed"));
        }
        if denied > 0 {
            parts.push(format!("{denied} denied"));
        }
        if cancelled > 0 {
            parts.push(format!("{cancelled} cancelled"));
        }

        if parts.is_empty() {
            "Tool activity".to_string()
        } else {
            parts.join(" · ")
        }
    }

    /// Returns `true` if any item inside this group is currently running.
    #[must_use]
    pub fn has_running(&self) -> bool {
        self.items
            .iter()
            .any(|item| item.status == zeal_protocol::ToolCallStatus::Running)
    }

    /// Returns `true` if any item inside this group failed or was denied.
    #[must_use]
    pub fn has_error(&self) -> bool {
        self.items.iter().any(ToolActivityItem::is_error)
    }

    /// Returns `true` if any item inside this group was denied.
    #[must_use]
    pub fn has_denied(&self) -> bool {
        self.items
            .iter()
            .any(|item| item.status == zeal_protocol::ToolCallStatus::Denied)
    }

    /// Returns `true` if any item inside this group was cancelled.
    #[must_use]
    pub fn has_cancelled(&self) -> bool {
        self.items
            .iter()
            .any(|item| item.status == zeal_protocol::ToolCallStatus::Cancelled)
    }

    /// Returns indices of `Failed` / `Denied` items that should stay visible even when collapsed.
    #[must_use]
    pub fn actionable_items(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| item.is_error().then_some(idx))
            .collect()
    }

    /// Sum of known item durations in milliseconds, if at least one item reported a duration.
    #[must_use]
    pub fn total_duration_ms(&self) -> Option<u64> {
        let mut any = false;
        let mut total = 0u64;
        for item in &self.items {
            if let Some(ms) = item.duration_ms {
                any = true;
                total = total.saturating_add(ms);
            }
        }
        any.then_some(total)
    }

    /// Groups consecutive routine completed `Read`/`Search` runs (`>= 3` items, no errors)
    /// into collapsible exploration clusters when the group is expanded.
    #[must_use]
    pub fn display_entries(&self) -> Vec<ToolDisplayEntry> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.items.len() {
            let is_routine_explore = |item: &ToolActivityItem| {
                item.kind.is_exploration()
                    && item.status == zeal_protocol::ToolCallStatus::Completed
                    && !item.expanded
            };
            if is_routine_explore(&self.items[i]) {
                let start = i;
                let mut read_count = 0usize;
                let mut search_count = 0usize;
                while i < self.items.len() && is_routine_explore(&self.items[i]) {
                    if self.items[i].kind == ToolRowKind::Read {
                        read_count += 1;
                    } else {
                        search_count += 1;
                    }
                    i += 1;
                }
                if i - start >= 3 {
                    out.push(ToolDisplayEntry::ExplorationCluster {
                        start_idx: start,
                        indices: (start..i).collect(),
                        read_count,
                        search_count,
                    });
                } else {
                    for idx in start..i {
                        out.push(ToolDisplayEntry::Single(idx));
                    }
                }
            } else {
                out.push(ToolDisplayEntry::Single(i));
                i += 1;
            }
        }
        out
    }
}

/// Sticky-bottom scroll discipline for the chat transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatScrollState {
    pub pinned_to_bottom: bool,
    pub unseen_while_scrolled: bool,
}

impl Default for ChatScrollState {
    fn default() -> Self {
        Self {
            pinned_to_bottom: true,
            unseen_while_scrolled: false,
        }
    }
}

/// How much of the streaming reply is on screen. Its block keeps all received text.
#[derive(Debug, Clone, Copy)]
pub struct ReplyReveal {
    seq: u64,
    shown: usize,
    at: Instant,
}

/// Time constant of the catch-up: each burst is mostly on screen after three of these.
const REVEAL_CATCH_UP_SECS: f32 = 0.1;
/// Slowest reveal, so the last few characters do not crawl.
const REVEAL_MIN_BYTES_PER_SEC: f32 = 240.0;
/// Longest step one frame may stand for, so text after a pause still arrives smoothly.
const REVEAL_MAX_STEP_SECS: f32 = 0.05;

impl ChatScrollState {
    /// GPUI `ScrollHandle` uses `0.0` at the top and `-max_offset_height` at the bottom.
    #[must_use]
    pub fn is_near_bottom(offset_y: f32, max_offset_height: f32, threshold: f32) -> bool {
        let max = max_offset_height.max(0.0);
        (offset_y + max) <= threshold.max(0.0)
    }

    pub fn update_from_scroll(&mut self, offset_y: f32, max_offset_height: f32) {
        let near = Self::is_near_bottom(offset_y, max_offset_height, 24.0);
        self.pinned_to_bottom = near;
        if near {
            self.unseen_while_scrolled = false;
        }
    }

    pub fn mark_streaming_content(&mut self) {
        if !self.pinned_to_bottom {
            self.unseen_while_scrolled = true;
        }
    }

    pub fn pin_to_bottom(&mut self) {
        self.pinned_to_bottom = true;
        self.unseen_while_scrolled = false;
    }

    /// Updates pin state from a mouse wheel event before GPUI applies `delta_y`.
    /// Upward deltas (`delta_y > 0.0`) unpin immediately so deliberate scroll-back
    /// is never snapped back to the bottom on the next frame.
    pub fn apply_wheel_scroll(&mut self, offset_y: f32, max_offset_height: f32, delta_y: f32) {
        let max = max_offset_height.max(0.0);
        if max <= 0.0 {
            self.pin_to_bottom();
            return;
        }
        if delta_y == 0.0 {
            return;
        }
        let next_y = (offset_y + delta_y).clamp(-max, 0.0);
        if delta_y > 0.0 {
            if next_y > -max {
                self.pinned_to_bottom = false;
            }
        } else {
            self.update_from_scroll(next_y, max);
        }
    }

    /// Updates pin state after keyboard scrolling (`Up`, `PageUp`, `Home`, `Down`, `PageDown`, `End`).
    pub fn apply_keyboard_scroll(
        &mut self,
        offset_y: f32,
        max_offset_height: f32,
        upward: bool,
        to_end: bool,
    ) {
        let max = max_offset_height.max(0.0);
        if to_end || max <= 0.0 {
            self.pin_to_bottom();
            return;
        }
        if upward {
            if offset_y > -max {
                self.pinned_to_bottom = false;
            }
        } else {
            self.update_from_scroll(offset_y, max);
        }
    }
}

/// A turn that did not complete, with what the user can do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryBlock {
    pub turn_seq: u64,
    pub kind: TurnFailureKind,
    pub reason: String,
    pub hint: Option<String>,
    pub reset_at_unix: Option<i64>,
    pub has_partial_output: bool,
    pub had_side_effects: bool,
    pub ambiguous_tools: bool,
    pub affected_tools: Vec<String>,
    pub details_expanded: bool,
}

impl RecoveryBlock {
    /// Whether the turn got far enough to go on from there.
    #[must_use]
    pub const fn can_continue(&self) -> bool {
        self.has_partial_output || self.had_side_effects
    }
}

/// In-memory unsent composer state scoped to a single session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposerDraft {
    pub text: String,
    /// `(anchor, head)` in the [`crate::text_cursor`] model; `None` puts the caret at the end.
    pub selection: Option<(usize, usize)>,
    pub attached_files: Vec<AttachedFile>,
    pub mention_suggestions: Vec<MentionSuggestion>,
    pub mention_selected: usize,
    pub slash_open: bool,
}

impl ComposerDraft {
    /// Returns `true` when the draft holds no unsent text, attachments, mentions, or slash menu.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
            && self.attached_files.is_empty()
            && self.mention_suggestions.is_empty()
            && !self.slash_open
    }
}

/// A prompt that was sent, until the session shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSubmission {
    pub session_id: String,
    pub content: String,
    pub raw_input: String,
    pub attached_files: Vec<AttachedFile>,
    /// Only a later message can be this one.
    pub baseline_seq: u64,
    /// The composer shows it again. It can still turn out that it arrived.
    pub restored: bool,
}

/// The backend settings of a session before a change that the daemon can refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendSnapshot {
    pub backend: BackendKind,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub reasoning_effort: Option<String>,
    pub account: Option<String>,
}

/// Collapsible end-of-turn summary rendered in the conversation transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnSummaryBlock {
    pub summary: zeal_protocol::TurnSummary,
    pub expanded: bool,
    /// Whether the turn's "Worked for" row is open.
    pub work_expanded: bool,
}

/// The intermediate work of a completed turn, behind one "Worked for" row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkFold {
    /// Block index of the turn summary.
    pub summary: usize,
    /// Blocks the closed row hides, in order. The row takes the place of the first.
    pub blocks: Vec<usize>,
    /// The final answer. Only its reasoning goes behind the row.
    pub answer: usize,
    pub expanded: bool,
}

/// Top-level renderable block in the centered ~720px chat canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatBlock {
    User(String),
    Assistant {
        thinking: String,
        thinking_expanded: bool,
        markdown: String,
        streaming: bool,
    },
    ToolGroup(ToolActivityGroup),
    SubagentCard {
        agent_id: String,
        expanded: bool,
    },
    TurnSummary(Box<TurnSummaryBlock>),
    Recovery(Box<RecoveryBlock>),
    SystemNotice(String),
    HandoffDivider {
        from: BackendKind,
        to: BackendKind,
        reason: String,
    },
}

/// Inline tool approval request awaiting a human decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub request_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub summary: String,
    pub detail: String,
    pub details: Option<zeal_protocol::PermissionRequestDetails>,
    pub inline_fully_visible: bool,
    pub reviewed_in_modal: bool,
}

impl PendingApproval {
    /// Returns `true` when session-wide approval (`PermissionScope::Session`) is permitted.
    #[must_use]
    pub fn allows_session(&self) -> bool {
        zeal_protocol::permission::allows_session_approval(&self.tool_name, self.details.as_ref())
    }
}

/// Builds the full escaped, column-wrapped detail lines (`Paths`, `Command`, `Arguments`)
/// for a pending approval.
#[must_use]
pub fn wrapped_permission_lines(approval: &PendingApproval, cols: usize) -> Vec<String> {
    let view = zeal_protocol::permission::build_permission_view(
        &approval.tool_name,
        &approval.summary,
        &approval.detail,
        approval.details.as_ref(),
    );
    let mut raw = Vec::new();
    if !view.paths.is_empty() {
        raw.push("Paths:".to_string());
        for p in &view.paths {
            raw.push(format!("  {p}"));
        }
    }
    if !view.command_lines.is_empty() {
        raw.push("Command:".to_string());
        for l in &view.command_lines {
            raw.push(format!("  {l}"));
        }
    }
    if !view.argument_lines.is_empty() {
        let heading = if approval.tool_name == "save_memory" {
            "Content:"
        } else {
            "Arguments:"
        };
        raw.push(heading.to_string());
        for l in &view.argument_lines {
            raw.push(format!("  {l}"));
        }
    }
    wrap_text_lines(raw, cols)
}

/// Builds every visible line of a pending approval (header, summary, warning, scope, and
/// details) wrapped to `cols`, used to determine whether the entire request fits inline.
#[must_use]
pub fn wrapped_permission_full_lines(approval: &PendingApproval, cols: usize) -> Vec<String> {
    let view = zeal_protocol::permission::build_permission_view(
        &approval.tool_name,
        &approval.summary,
        &approval.detail,
        approval.details.as_ref(),
    );
    let mut raw = Vec::new();
    if let Some(badge) = &view.mcp_badge {
        raw.push(format!("{badge} {}", view.tool_label));
    } else {
        raw.push(view.tool_label);
    }
    for l in view.summary_lines {
        if !l.is_empty() {
            raw.push(l);
        }
    }
    if let Some(w) = view.warning {
        raw.push(w);
    }
    raw.extend(view.scope_lines);
    let mut out = wrap_text_lines(raw, cols);
    out.extend(wrapped_permission_lines(approval, cols));
    out
}

fn wrap_text_lines(raw: Vec<String>, cols: usize) -> Vec<String> {
    let width = cols.max(1);
    let mut wrapped = Vec::new();
    for line in raw {
        if line.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut count = 0usize;
        for c in line.chars() {
            if count >= width {
                wrapped.push(std::mem::take(&mut cur));
                count = 0;
            }
            cur.push(c);
            count += 1;
        }
        wrapped.push(cur);
    }
    wrapped
}

/// When the reply to the prompt that was just sent reached the window, for the
/// `chat timing` log line. It holds only clock readings and the sequence number.
#[derive(Debug, Clone, Copy)]
pub struct ClientTurnTiming {
    pub sent: Instant,
    pub turn_seq: Option<u64>,
    pub first_text: Option<Instant>,
    pub painted: Option<Instant>,
    pub completed: Option<Instant>,
}

/// A newer release that the daemon found. `zeal update` installs it, never the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateNotice {
    pub latest: Option<String>,
    pub message: String,
}

/// Repo-local workspace trust banner state (D19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTrustBanner {
    pub workspace_root: String,
    pub state: WorkspaceTrustState,
    pub bundle_sha256: Option<String>,
    pub files: Vec<ProjectConfigFile>,
    pub notices: Vec<String>,
}

impl WorkspaceTrustBanner {
    /// Returns `true` when the workspace is restricted to Plan mode until trusted.
    #[must_use]
    pub const fn is_restricted(&self) -> bool {
        self.state.is_restricted()
    }

    /// Returns `true` when an existing trust record can be revoked.
    #[must_use]
    pub const fn can_revoke(&self) -> bool {
        matches!(
            self.state,
            WorkspaceTrustState::Trusted | WorkspaceTrustState::Changed
        )
    }
}

/// Hostname and Git metadata displayed in the titlebar, launchpad, and composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfoState {
    pub workspace_root: String,
    pub hostname: String,
    pub git_branch: Option<String>,
    pub is_git_repo: bool,
}

impl WorkspaceInfoState {
    /// Returns the short directory basename of `workspace_root`.
    #[must_use]
    pub fn repo_name(&self) -> String {
        std::path::Path::new(&self.workspace_root)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.workspace_root.clone())
    }
}

/// Pure display model for the composer model trigger button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTrigger {
    pub name: String,
    pub note: Option<String>,
    pub tooltip: String,
}

/// Formats a token count with comma grouping for typical windows (`20,996`, `1,048,576`)
/// and switches to compact suffixes (`1.5B`, `500M`) for very large counts so the compact
/// popover never overflows or wraps.
fn format_context_tokens(tokens: u64, compact: bool) -> String {
    if compact {
        for (unit, suffix) in [
            (1_000_000_000_000u64, "T"),
            (1_000_000_000u64, "B"),
            (1_000_000u64, "M"),
            (1_000u64, "k"),
        ] {
            if tokens >= unit {
                let whole = tokens / unit;
                let tenths = (tokens % unit) / (unit / 10);
                return if tenths == 0 {
                    format!("{whole}{suffix}")
                } else {
                    format!("{whole}.{tenths}{suffix}")
                };
            }
        }
        return tokens.to_string();
    }
    let digits = tokens.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        let remaining = digits.len() - idx;
        if idx > 0 && remaining % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Snapshot of context window usage formatted for the composer ring popover.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextBreakdown {
    pub used_tokens: u64,
    pub capacity_tokens: Option<u64>,
    pub remaining_tokens: Option<u64>,
    pub percent: Option<u8>,
    pub fill_fraction: f32,
    pub is_estimated: bool,
    pub over_limit: bool,
    pub percent_label: String,
    pub usage_label: String,
    pub remaining_label: String,
}

/// Transient hover/focus/Escape state for the composer context-window ring popover.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextRingState {
    pub hovered: bool,
    pub focused: bool,
    /// Set when Escape dismisses the popover while the ring stays hovered or focused;
    /// cleared on pointer departure, blur, or re-entry.
    pub dismissed_by_escape: bool,
}

impl ContextRingState {
    /// Whether the context-window breakdown popover should be visible.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        (self.hovered || self.focused) && !self.dismissed_by_escape
    }

    /// Updates pointer hover state. Re-entering or leaving clears Escape suppression.
    pub fn set_hovered(&mut self, hovered: bool) -> bool {
        let prev = *self;
        self.hovered = hovered;
        if (hovered && !prev.hovered) || (!hovered && !self.focused) {
            self.dismissed_by_escape = false;
        }
        *self != prev
    }

    /// Updates keyboard focus state. Focusing or blurring clears Escape suppression.
    pub fn set_focused(&mut self, focused: bool) -> bool {
        let prev = *self;
        self.focused = focused;
        if (focused && !prev.focused) || (!focused && !self.hovered) {
            self.dismissed_by_escape = false;
        }
        *self != prev
    }

    /// Toggles the popover while focused (e.g. via Enter/Space).
    pub fn toggle(&mut self) -> bool {
        if self.is_open() {
            self.dismissed_by_escape = true;
            true
        } else if self.focused || self.hovered {
            self.dismissed_by_escape = false;
            true
        } else {
            false
        }
    }

    /// Dismisses the popover on Escape. Returns `true` if it was open and consumed Escape.
    pub fn dismiss_escape(&mut self) -> bool {
        if !self.is_open() {
            return false;
        }
        self.dismissed_by_escape = true;
        true
    }

    /// Resets transient ring interaction state.
    pub fn reset(&mut self) -> bool {
        let prev = *self;
        *self = Self::default();
        *self != prev
    }
}

/// Compact token usage state powering the composer `◔` context window gauge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextGauge {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_micros: u64,
    /// `0` while no limit is known.
    pub window_tokens: u64,
    /// UTF-8 bytes observed in messages or streaming deltas since the last
    /// authoritative `UsageUpdated` event.
    pub unmeasured_bytes: u64,
    /// `true` when the displayed total comes from a post-compaction estimate
    /// rather than a provider usage report.
    pub compacted_estimate: bool,
}

impl ContextGauge {
    /// Records streamed or submitted text bytes not yet reflected in `UsageUpdated`.
    pub fn note_unmeasured_bytes(&mut self, bytes: usize) {
        self.unmeasured_bytes = self.unmeasured_bytes.saturating_add(bytes as u64);
    }

    /// Clears pending client-side estimates once the provider reports usage.
    pub fn clear_estimate(&mut self) {
        self.unmeasured_bytes = 0;
        self.compacted_estimate = false;
    }

    /// Updates the gauge after context compaction until the next provider report.
    pub fn apply_compaction(&mut self, tokens_after: u64) {
        self.input_tokens = tokens_after;
        self.cached_tokens = 0;
        self.output_tokens = 0;
        self.unmeasured_bytes = 0;
        self.compacted_estimate = true;
    }

    /// Authoritative token sum from the last `UsageUpdated` event.
    #[must_use]
    pub const fn reported_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Rough client-side token estimate for unmeasured bytes (`bytes / 3`, rounded up),
    /// matching `zeal_core::context::estimate_tokens`.
    #[must_use]
    pub const fn estimated_delta_tokens(&self) -> u64 {
        self.unmeasured_bytes.div_ceil(3)
    }

    /// Effective used tokens, combining reported counts with any unmeasured streaming estimate.
    #[must_use]
    pub const fn used_tokens(&self) -> u64 {
        self.reported_tokens()
            .saturating_add(self.estimated_delta_tokens())
    }

    /// Whether the displayed token count includes a client-side or compaction estimate.
    #[must_use]
    pub const fn is_estimated(&self) -> bool {
        self.unmeasured_bytes > 0 || self.compacted_estimate
    }

    /// Remaining tokens before the reported context limit, or `None` when the limit is unknown.
    /// Clamped at `0` so over-limit usage never produces a negative count.
    #[must_use]
    pub const fn remaining_tokens(&self) -> Option<u64> {
        if self.window_tokens == 0 {
            None
        } else {
            Some(self.window_tokens.saturating_sub(self.used_tokens()))
        }
    }

    /// Clamped percentage in `0..=100`, or `None` when the context window limit is unknown.
    #[must_use]
    pub fn percent(&self) -> Option<u8> {
        if self.window_tokens == 0 {
            return None;
        }
        let pct = ((self.used_tokens() as f64) / (self.window_tokens as f64) * 100.0).round();
        Some(pct.clamp(0.0, 100.0) as u8)
    }

    /// Clamped fraction in `0.0..=1.0` representing context window fill.
    #[must_use]
    pub fn fill_fraction(&self) -> f32 {
        if self.window_tokens == 0 {
            return 0.0;
        }
        ((self.used_tokens() as f64) / (self.window_tokens as f64)).clamp(0.0, 1.0) as f32
    }

    /// Builds the compact popover breakdown from actual session usage and limit.
    #[must_use]
    pub fn breakdown(&self) -> ContextBreakdown {
        let used_tokens = self.used_tokens();
        let is_estimated = self.is_estimated();
        let capacity_tokens = (self.window_tokens > 0).then_some(self.window_tokens);
        let remaining_tokens = self.remaining_tokens();
        let over_limit = capacity_tokens.is_some_and(|cap| used_tokens > cap);
        let fill_fraction = self.fill_fraction();
        let percent = self.percent();
        let compact = used_tokens >= 100_000_000 || self.window_tokens >= 100_000_000;
        let tilde = if is_estimated { "~" } else { "" };

        let percent_label = match percent {
            Some(pct) => format!("{tilde}{pct}%"),
            None => "Unknown".to_string(),
        };
        let usage_label = match capacity_tokens {
            Some(cap) => format!(
                "{tilde}{} / {} tokens",
                format_context_tokens(used_tokens, compact),
                format_context_tokens(cap, compact)
            ),
            None => format!(
                "{tilde}{} / Unknown",
                format_context_tokens(used_tokens, compact)
            ),
        };
        let remaining_label = match remaining_tokens {
            Some(_) if over_limit => "0 tokens remaining · over reported limit".to_string(),
            Some(rem) if is_estimated => format!(
                "~{} tokens remaining · estimated",
                format_context_tokens(rem, compact)
            ),
            Some(rem) => format!("{} tokens remaining", format_context_tokens(rem, compact)),
            None if is_estimated => "Estimated · limit not reported".to_string(),
            None => "Limit not reported".to_string(),
        };

        ContextBreakdown {
            used_tokens,
            capacity_tokens,
            remaining_tokens,
            percent,
            fill_fraction,
            is_estimated,
            over_limit,
            percent_label,
            usage_label,
            remaining_label,
        }
    }

    /// Compact glyph representing approximate context window utilization.
    #[must_use]
    pub fn ring_glyph(&self) -> &'static str {
        let f = self.fill_fraction();
        if f >= 0.875 {
            "●"
        } else if f >= 0.625 {
            "◕"
        } else if f >= 0.375 {
            "◑"
        } else if f >= 0.125 {
            "◔"
        } else {
            "○"
        }
    }
}

/// Prompt waiting for isolated worktree creation before being sent to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWorktreePrompt {
    pub session_id: String,
    pub content: String,
    pub raw_input: String,
    pub attached_files: Vec<AttachedFile>,
}

/// File attached to the chat composer awaiting submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedFile {
    pub path: std::path::PathBuf,
    pub name: String,
    pub size_bytes: Option<u64>,
    pub is_image: bool,
}

impl AttachedFile {
    /// Builds an [`AttachedFile`] from a local filesystem path.
    #[must_use]
    pub fn from_path(path: std::path::PathBuf) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let size_bytes = std::fs::metadata(&path).ok().map(|m| m.len());
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let is_image = matches!(
            ext.as_deref(),
            Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "ico")
        );
        Self {
            path,
            name,
            size_bytes,
            is_image,
        }
    }
}

/// Formats a user prompt together with any attached files. Files inside
/// `workspace_root` are emitted as `@relative/path` mentions; external files
/// are referenced with their full path.
#[must_use]
pub fn format_prompt_with_attachments(
    text: &str,
    attachments: &[AttachedFile],
    workspace_root: &str,
) -> String {
    let trimmed = text.trim();
    if attachments.is_empty() {
        return trimmed.to_string();
    }
    let root = std::path::Path::new(workspace_root);
    let mut refs = Vec::with_capacity(attachments.len());
    for file in attachments {
        if let Ok(rel) = file.path.strip_prefix(root) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            refs.push(format!("@{rel_str}"));
        } else {
            refs.push(format!("[Attached file: {}]", file.path.to_string_lossy()));
        }
    }
    if trimmed.is_empty() {
        refs.join("\n")
    } else {
        format!("{}\n\n{trimmed}", refs.join("\n"))
    }
}

/// Whether the New Project modal opens an existing folder or creates a new one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NewProjectMode {
    #[default]
    OpenExisting,
    CreateNew,
}

/// Active text field inside the New Project modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NewProjectField {
    #[default]
    Name,
    Folder,
}

/// Default starter prompt offered as a click-to-fill suggestion after onboarding finishes.
pub const ONBOARDING_STARTER_PROMPT: &str =
    "Explain how this project is organized without changing any files.";

/// Active step of the desktop first-run onboarding flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupStep {
    Welcome,
    Agent,
    Project,
    Pending,
    #[default]
    Done,
}

/// Connection path selected on the Connect an agent onboarding step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupAgentMode {
    #[default]
    Cli,
    ApiKey,
}

/// Keyboard focus target inside the onboarding modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupFocus {
    #[default]
    Primary,
    Skip,
    Back,
    Model,
    ApiKey,
    ProjectName,
    ProjectFolder,
    ProjectBrowse,
}

/// Inputs used to decide whether desktop first-run setup should appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupInputs {
    pub explicit_session_attach: bool,
    pub setup_status: Option<SetupStatus>,
    pub has_prior_sessions: bool,
    pub explicit_usable_agent: bool,
    pub has_safe_launch_folder: bool,
    pub manual_reopen: bool,
}

/// Evaluates first-run onboarding entry precedence rules without side effects.
#[must_use]
pub fn setup_entry(input: &SetupInputs) -> Option<SetupStep> {
    if input.manual_reopen {
        return Some(SetupStep::Welcome);
    }
    if input.explicit_session_attach {
        return None;
    }
    if input.setup_status.is_some() || input.has_prior_sessions {
        return None;
    }
    if input.explicit_usable_agent && input.has_safe_launch_folder {
        return None;
    }
    Some(SetupStep::Welcome)
}

/// Evidence-based status label for an onboarding provider row.
#[must_use]
pub fn setup_provider_status_label(status: &ProviderHealthStatus, is_cli: bool) -> &'static str {
    match status {
        ProviderHealthStatus::ExecutableFound { .. } => "Sign-in not verified",
        ProviderHealthStatus::Ready => {
            if is_cli {
                "Sign-in not verified"
            } else {
                "Key configured"
            }
        }
        ProviderHealthStatus::RateLimited { .. } => "Rate limited",
        ProviderHealthStatus::Unavailable { .. } => {
            if is_cli {
                "Not installed"
            } else {
                "Key missing"
            }
        }
    }
}

/// Evidence-based status label for an onboarding or Settings health entry,
/// preferring the probed CLI sign-in state when available.
#[must_use]
pub fn setup_provider_entry_status_label(
    entry: &ProviderHealthEntry,
    is_cli: bool,
) -> &'static str {
    if is_cli
        && entry.acp_agent.is_none()
        && matches!(entry.backend, BackendKind::Claude | BackendKind::Codex)
    {
        return cli_sign_in_label(entry);
    }
    setup_provider_status_label(&entry.status, is_cli)
}

/// Infers the direct LLM provider implied by a model identifier prefix or family name.
#[must_use]
pub fn model_provider_for_id(model: &str) -> LlmProviderKind {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("gemini/") || lower.starts_with("gemini") {
        LlmProviderKind::Gemini
    } else if lower.starts_with("openai/")
        || lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        LlmProviderKind::OpenAi
    } else {
        LlmProviderKind::Anthropic
    }
}

/// Secret-free state for the desktop first-run onboarding flow.
///
/// Raw API key input is never stored here; it reuses `SettingsViewState::api_key_entry`
/// so secrets stay masked and wiped on exit, change, submit, or failure.
#[derive(Debug, Clone)]
pub struct SetupState {
    pub open: bool,
    pub step: SetupStep,
    pub resolving: bool,
    pub manual_reopen: bool,
    pub return_to_settings: bool,
    pub status: Option<SetupStatus>,
    pub has_prior_sessions: bool,
    pub explicit_session_attach: bool,
    pub launch_backend: Option<BackendKind>,
    pub launch_model: Option<String>,
    pub launch_acp_agent: Option<String>,
    pub launch_folder: Option<String>,
    pub pending_launch_workspace: Option<String>,
    pub agent_mode: SetupAgentMode,
    pub selected_backend: BackendKind,
    pub selected_acp_agent: Option<String>,
    pub selected_provider: LlmProviderKind,
    pub selected_model: Option<String>,
    pub save_as_default: bool,
    pub awaiting_default_save: bool,
    pub default_save_error: Option<String>,
    pub awaiting_status_save: Option<SetupStatus>,
    pub status_save_error: Option<String>,
    pub api_key_error: Option<String>,
    pub pending_project_root: Option<String>,
    pub created_project_dir: Option<String>,
    pub pending_request_id: u64,
    pub active_request_id: Option<u64>,
    pub session_create_error: Option<String>,
    pub session_confirmed: bool,
    pub show_starter_suggestion: bool,
    pub provider_health: Vec<ProviderHealthEntry>,
    pub skip_requested_while_resolving: bool,
    pub focus: SetupFocus,
    pub return_focus: InputFocus,
    pub offline_notice: Option<String>,
    pub default_saved: bool,
    /// Pending explicit action to finish after saving defaults, if any.
    pub pending_advance_to_project: bool,
    /// True once the initial `SettingsSnapshot` resolved the launch decision.
    pub resolved_once: bool,
    /// True when the deferred launch workspace should now be created by the view layer.
    pub deferred_launch_ready: bool,
}

impl Default for SetupState {
    fn default() -> Self {
        Self {
            open: false,
            step: SetupStep::Done,
            resolving: false,
            manual_reopen: false,
            return_to_settings: false,
            status: None,
            has_prior_sessions: false,
            explicit_session_attach: false,
            launch_backend: None,
            launch_model: None,
            launch_acp_agent: None,
            launch_folder: None,
            pending_launch_workspace: None,
            agent_mode: SetupAgentMode::Cli,
            selected_backend: BackendKind::Claude,
            selected_acp_agent: None,
            selected_provider: LlmProviderKind::Anthropic,
            selected_model: None,
            save_as_default: true,
            awaiting_default_save: false,
            default_save_error: None,
            awaiting_status_save: None,
            status_save_error: None,
            api_key_error: None,
            pending_project_root: None,
            created_project_dir: None,
            pending_request_id: 0,
            active_request_id: None,
            session_create_error: None,
            session_confirmed: false,
            show_starter_suggestion: false,
            provider_health: Vec::new(),
            skip_requested_while_resolving: false,
            focus: SetupFocus::Primary,
            return_focus: InputFocus::Composer,
            offline_notice: None,
            default_saved: false,
            pending_advance_to_project: false,
            resolved_once: false,
            deferred_launch_ready: false,
        }
    }
}

impl SetupState {
    /// Returns the provider health entry for a CLI/ACP backend, if known.
    #[must_use]
    pub fn cli_health(
        &self,
        backend: BackendKind,
        acp_agent: Option<&str>,
    ) -> Option<&ProviderHealthEntry> {
        self.provider_health.iter().find(|entry| {
            entry.backend == backend
                && entry.llm_provider.is_none()
                && if backend == BackendKind::Acp {
                    entry.acp_agent.as_deref() == acp_agent
                } else {
                    entry.acp_agent.is_none()
                }
        })
    }

    /// Returns the provider health entry for a direct-API native provider, if known.
    #[must_use]
    pub fn native_health(&self, provider: LlmProviderKind) -> Option<&ProviderHealthEntry> {
        self.provider_health.iter().find(|entry| {
            entry.backend == BackendKind::Native && entry.llm_provider == Some(provider)
        })
    }

    /// Allocates and stores the next request ID for onboarding session creation.
    pub fn begin_session_request(&mut self, workspace_root: String) -> u64 {
        self.pending_request_id = self.pending_request_id.wrapping_add(1);
        let id = self.pending_request_id;
        self.active_request_id = Some(id);
        self.pending_project_root = Some(workspace_root);
        self.session_create_error = None;
        self.session_confirmed = false;
        self.step = SetupStep::Pending;
        id
    }

    /// Returns the provider-specific env var name shown in recovery hints.
    #[must_use]
    pub fn env_var_name(provider: LlmProviderKind) -> &'static str {
        match provider {
            LlmProviderKind::Anthropic => "ANTHROPIC_API_KEY",
            LlmProviderKind::OpenAi => "OPENAI_API_KEY",
            LlmProviderKind::Gemini => "GEMINI_API_KEY",
        }
    }
}

/// Strips Windows verbatim (`\\?\`) prefixes, converting `\\?\UNC\server\share\...`
/// back to `\\server\share\...`.
#[must_use]
pub fn strip_windows_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

fn clamp_char_boundary(s: &str, pos: usize) -> usize {
    let mut idx = pos.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// State for the centered New Project / Add Project modal popup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewProjectModalState {
    pub open: bool,
    pub mode: NewProjectMode,
    pub focus: NewProjectField,
    pub name: String,
    pub folder: String,
    /// Caret byte offset within `name`; `None` means end of string.
    pub name_cursor: Option<usize>,
    /// Caret byte offset within `folder`; `None` means end of string.
    pub folder_cursor: Option<usize>,
    pub init_git: bool,
    pub error: Option<String>,
}

impl NewProjectModalState {
    /// Opens the modal in `OpenExisting` mode, seeding the folder field from `current_workspace`.
    pub fn open_for(&mut self, current_workspace: &str) {
        self.open_for_mode(current_workspace, NewProjectMode::OpenExisting);
    }

    /// Opens the modal in the requested `mode`, seeding the folder field from `current_workspace`.
    pub fn open_for_mode(&mut self, current_workspace: &str, mode: NewProjectMode) {
        self.open = true;
        self.mode = mode;
        self.focus = match mode {
            NewProjectMode::OpenExisting => NewProjectField::Folder,
            NewProjectMode::CreateNew => NewProjectField::Name,
        };
        self.name.clear();
        self.name_cursor = None;
        self.folder_cursor = None;
        self.init_git = true;
        self.error = None;
        if current_workspace.trim().is_empty() {
            self.folder.clear();
        } else {
            let current = std::path::Path::new(current_workspace);
            self.folder = current
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(current)
                .to_string_lossy()
                .into_owned();
        }
    }

    /// Closes the modal and clears transient validation errors.
    pub fn close(&mut self) {
        self.open = false;
        self.error = None;
    }

    /// Updates the folder field after choosing a directory in the native picker.
    pub fn set_picked_folder(&mut self, path: &std::path::Path) {
        self.folder = path.to_string_lossy().into_owned();
        self.folder_cursor = None;
        if self.mode == NewProjectMode::OpenExisting
            && self.name.trim().is_empty()
            && let Some(basename) = path.file_name().map(|n| n.to_string_lossy().into_owned())
        {
            self.name = basename;
            self.name_cursor = None;
        }
        self.error = None;
    }

    /// Returns the resolved project directory path for the current mode and inputs.
    #[must_use]
    pub fn target_path(&self) -> Option<std::path::PathBuf> {
        let folder = self.folder.trim();
        if folder.is_empty() {
            return None;
        }
        match self.mode {
            NewProjectMode::OpenExisting => Some(std::path::PathBuf::from(folder)),
            NewProjectMode::CreateNew => {
                let name = self.name.trim();
                if name.is_empty() {
                    None
                } else {
                    Some(std::path::PathBuf::from(folder).join(name))
                }
            }
        }
    }

    /// Returns the clamped UTF-8 byte offset of the caret for `field`.
    #[must_use]
    pub fn cursor_byte_offset(&self, field: NewProjectField) -> usize {
        let (text, cursor) = match field {
            NewProjectField::Name => (&self.name, self.name_cursor),
            NewProjectField::Folder => (&self.folder, self.folder_cursor),
        };
        match cursor {
            Some(pos) => clamp_char_boundary(text, pos),
            None => text.len(),
        }
    }

    /// Updates focus and clamps the newly focused field's cursor to a valid UTF-8 boundary.
    pub fn set_focus(&mut self, field: NewProjectField) {
        self.focus = field;
        match field {
            NewProjectField::Name => {
                if let Some(pos) = self.name_cursor {
                    let clamped = clamp_char_boundary(&self.name, pos);
                    self.name_cursor = (clamped < self.name.len()).then_some(clamped);
                }
            }
            NewProjectField::Folder => {
                if let Some(pos) = self.folder_cursor {
                    let clamped = clamp_char_boundary(&self.folder, pos);
                    self.folder_cursor = (clamped < self.folder.len()).then_some(clamped);
                }
            }
        }
    }

    /// Inserts `text` at the active field's caret position and advances the caret.
    pub fn insert_str(&mut self, text: &str) {
        let (field, cursor) = self.active_field_and_cursor_mut();
        let pos = cursor.map_or(field.len(), |p| clamp_char_boundary(field, p));
        field.insert_str(pos, text);
        let new_pos = pos + text.len();
        *cursor = (new_pos < field.len()).then_some(new_pos);
        self.error = None;
    }

    /// Deletes the character immediately before the active field's caret.
    pub fn backspace(&mut self) {
        let (field, cursor) = self.active_field_and_cursor_mut();
        let pos = cursor.map_or(field.len(), |p| clamp_char_boundary(field, p));
        if pos > 0 {
            let prev = field[..pos]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i);
            field.drain(prev..pos);
            *cursor = (prev < field.len()).then_some(prev);
        }
        self.error = None;
    }

    /// Deletes the character immediately after the active field's caret.
    pub fn delete(&mut self) {
        let (field, cursor) = self.active_field_and_cursor_mut();
        let pos = cursor.map_or(field.len(), |p| clamp_char_boundary(field, p));
        if pos < field.len() {
            let next = field[pos..]
                .chars()
                .next()
                .map_or(pos, |c| pos + c.len_utf8());
            field.drain(pos..next);
            *cursor = (pos < field.len()).then_some(pos);
        }
        self.error = None;
    }

    /// Moves the active field's caret one Unicode scalar value to the left.
    pub fn move_left(&mut self) {
        let (field, cursor) = self.active_field_and_cursor_mut();
        let pos = cursor.map_or(field.len(), |p| clamp_char_boundary(field, p));
        let prev = field[..pos]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        *cursor = (prev < field.len()).then_some(prev);
    }

    /// Moves the active field's caret one Unicode scalar value to the right.
    pub fn move_right(&mut self) {
        let (field, cursor) = self.active_field_and_cursor_mut();
        let pos = cursor.map_or(field.len(), |p| clamp_char_boundary(field, p));
        let next = field[pos..]
            .chars()
            .next()
            .map_or(pos, |c| pos + c.len_utf8());
        *cursor = (next < field.len()).then_some(next);
    }

    /// Moves the active field's caret to the start of the string.
    pub fn move_home(&mut self) {
        let (field, cursor) = self.active_field_and_cursor_mut();
        *cursor = (!field.is_empty()).then_some(0);
    }

    /// Moves the active field's caret to the end of the string.
    pub fn move_end(&mut self) {
        let (_field, cursor) = self.active_field_and_cursor_mut();
        *cursor = None;
    }

    fn active_field_and_cursor_mut(&mut self) -> (&mut String, &mut Option<usize>) {
        match self.focus {
            NewProjectField::Name => (&mut self.name, &mut self.name_cursor),
            NewProjectField::Folder => (&mut self.folder, &mut self.folder_cursor),
        }
    }

    /// Mutable reference to whichever text field currently has focus.
    pub fn active_field_mut(&mut self) -> &mut String {
        match self.focus {
            NewProjectField::Name => &mut self.name,
            NewProjectField::Folder => &mut self.folder,
        }
    }
}

/// Preferred width (px) for the floating session Activity popover.
pub const ACTIVITY_PREFERRED_WIDTH_PX: f32 = 264.0;
/// Minimum conversation width (px) needed to display the Activity popover expanded.
pub const ACTIVITY_MIN_WIDTH_PX: f32 = 220.0;
/// Minimum height (px) inside the popover to fit its header plus one content row.
pub const ACTIVITY_HEADER_AND_ONE_ROW_PX: f32 = 88.0;
/// Vertical space (px) reserved for the composer below the Activity popover.
pub const ACTIVITY_COMPOSER_RESERVE_PX: f32 = 128.0;
/// Top inset (px) separating the Activity popover from the conversation pane edge.
pub const ACTIVITY_TOP_INSET_PX: f32 = 8.0;

/// Window-local state for the collapsible session Activity popover.
///
/// Preserves `pinned` across collapse and session switches; only explicit close
/// clears `open`, `pinned`, and `collapsed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActivityState {
    pub open: bool,
    pub pinned: bool,
    pub collapsed: bool,
}

impl ActivityState {
    /// Returns `true` when the popover body should be rendered expanded.
    #[must_use]
    pub const fn is_expanded(&self) -> bool {
        self.open && !self.collapsed
    }

    /// Computes the clamped popover width (px) inside a conversation of `conversation_width`.
    #[must_use]
    pub fn popover_width(conversation_width: f32) -> f32 {
        (conversation_width - 16.0).clamp(0.0, ACTIVITY_PREFERRED_WIDTH_PX)
    }

    /// Computes the maximum popover height (px) above the composer.
    #[must_use]
    pub fn popover_max_height(conversation_height: f32) -> f32 {
        (conversation_height - ACTIVITY_COMPOSER_RESERVE_PX - ACTIVITY_TOP_INSET_PX).max(0.0)
    }

    /// Opens and expands the popover without altering `pinned`.
    pub fn open_panel(&mut self) {
        self.open = true;
        self.collapsed = false;
    }

    /// Toggles the popover: closed -> open, collapsed -> expanded, pinned+expanded -> collapsed,
    /// transient+expanded -> closed.
    pub fn toggle(&mut self) {
        if !self.open {
            self.open = true;
            self.collapsed = false;
        } else if self.collapsed {
            self.collapsed = false;
        } else if self.pinned {
            self.collapsed = true;
        } else {
            self.close();
        }
    }

    /// Toggles pin state; pinning a closed popover opens it expanded.
    pub fn toggle_pin(&mut self) {
        self.pinned = !self.pinned;
        if self.pinned {
            self.open = true;
            self.collapsed = false;
        }
    }

    /// Collapses an open popover while retaining its `pinned` state.
    pub fn collapse(&mut self) {
        if self.open {
            self.collapsed = true;
        }
    }

    /// Expands an open popover.
    pub fn expand(&mut self) {
        if self.open {
            self.collapsed = false;
        }
    }

    /// Explicitly closes the popover and clears `pinned` and `collapsed`.
    pub fn close(&mut self) {
        self.open = false;
        self.pinned = false;
        self.collapsed = false;
    }

    /// Auto-collapses the popover when a permission decision is waiting or when
    /// the conversation viewport cannot fit its header and one row above the
    /// composer. Retains `pinned` so it can be restored once space/decisions clear.
    pub fn sync_constraints(
        &mut self,
        conversation_width: f32,
        conversation_height: f32,
        has_pending_permission: bool,
    ) {
        if !self.open || self.collapsed {
            return;
        }
        let max_h = Self::popover_max_height(conversation_height);
        if has_pending_permission
            || max_h < ACTIVITY_HEADER_AND_ONE_ROW_PX
            || conversation_width < ACTIVITY_MIN_WIDTH_PX
        {
            self.collapsed = true;
        }
    }
}

/// Headline status classification prioritized by urgency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityStatusKind {
    WaitingApproval,
    Failed,
    Working,
    Interrupted,
    Cancelled,
    Idle,
}

impl ActivityStatusKind {
    /// Returns a concise accessible label for status indicators.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WaitingApproval => "Waiting for approval",
            Self::Failed => "Failed",
            Self::Working => "Working",
            Self::Interrupted => "Interrupted",
            Self::Cancelled => "Cancelled",
            Self::Idle => "Idle",
        }
    }
}

/// Display projection for a pull request linked to the active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityPullOverview {
    pub key: zeal_protocol::PullKey,
    pub key_label: String,
    pub number: u64,
    pub title: String,
    pub status_label: String,
    pub url: String,
}

/// Saved Right Pane and focus snapshot restored when closing GitHub PR Review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullReviewReturnSnapshot {
    pub right_pane_open: bool,
    pub saved_panes_before_focus: Option<(bool, bool)>,
    pub right_pane: crate::right_pane::RightPaneViewSnapshot,
    pub input_focus: InputFocus,
}

/// Independent page state for the Checks section of the GitHub PR Review view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewChecksPageState {
    pub page: Option<zeal_protocol::ChecksPage>,
    pub page_number: u32,
    pub loading: bool,
    pub loading_more: bool,
    pub failure: Option<zeal_protocol::ReviewFailureKind>,
    pub message: Option<String>,
    pub safe_url: Option<String>,
    pub fetched_at_unix: Option<i64>,
}

/// Independent page state for the Discussion section of the GitHub PR Review view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDiscussionPageState {
    pub page: Option<zeal_protocol::DiscussionPage>,
    pub page_number: u32,
    pub loading: bool,
    pub loading_more: bool,
    pub failure: Option<zeal_protocol::ReviewFailureKind>,
    pub message: Option<String>,
    pub safe_url: Option<String>,
    pub fetched_at_unix: Option<i64>,
}

/// Cached bounded job log state scoped by `(head_sha, job_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewJobLogState {
    pub head_sha: String,
    pub run_id: u64,
    pub run_attempt: u32,
    pub job_id: u64,
    pub loading: bool,
    pub excerpt: Option<zeal_protocol::JobLogExcerpt>,
    pub failure: Option<zeal_protocol::ReviewFailureKind>,
    pub message: Option<String>,
    pub safe_url: Option<String>,
}

/// Inline preview/send state for selected PR review feedback (never touches composer draft).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewFeedbackPanelState {
    pub open: bool,
    pub loading: bool,
    pub sending: bool,
    pub pending_request_id: Option<u64>,
    pub preview: Option<zeal_protocol::FeedbackPreview>,
    pub error: Option<String>,
    pub sent_notice: Option<String>,
}

/// Editable field currently focused inside the PR draft view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PullDraftField {
    #[default]
    None,
    Title,
    Body,
    BaseBranch,
    HeadBranch,
}

/// Deferred navigation action held behind an inline discard-draft confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingDraftDiscard {
    CloseReview,
    OpenPull(zeal_protocol::PullKey),
    RebuildDraft,
    SelectRemote(String, String),
    OpenPreparePr,
}

/// Editable in-memory PR draft state (works without write credentials; never touches composer).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullDraftState {
    pub loading: bool,
    pub pending_request_id: Option<u64>,
    pub error: Option<String>,
    pub evidence: Option<zeal_protocol::PullDraftEvidence>,
    pub existing_pull: Option<zeal_protocol::PullKey>,
    pub selected_remote: Option<(String, String)>,
    pub base_branch: String,
    pub head_owner: String,
    pub head_repo: String,
    pub head_branch: String,
    pub title: String,
    pub body: String,
    pub initial_title: String,
    pub initial_body: String,
    pub original_title: Option<String>,
    pub original_body: Option<String>,
    pub focused_field: PullDraftField,
    pub cursor: crate::text_cursor::TextCursor,
    pub discard_confirm: bool,
    pub pending_discard_action: Option<PendingDraftDiscard>,
}

impl PullDraftState {
    /// Returns `true` when title or body differs from the loaded draft baseline.
    #[must_use]
    pub fn has_unsaved_edits(&self) -> bool {
        self.title != self.initial_title || self.body != self.initial_body
    }

    /// Returns `true` in update mode when the edited draft differs from remote PR text.
    #[must_use]
    pub fn has_remote_diff(&self) -> bool {
        self.original_title
            .as_deref()
            .is_some_and(|orig| orig != self.title)
            || self
                .original_body
                .as_deref()
                .is_some_and(|orig| orig != self.body)
    }

    /// Returns a mutable reference to the currently focused text field, if any.
    pub fn focused_text_mut(&mut self) -> Option<&mut String> {
        match self.focused_field {
            PullDraftField::None => None,
            PullDraftField::Title => Some(&mut self.title),
            PullDraftField::Body => Some(&mut self.body),
            PullDraftField::BaseBranch => Some(&mut self.base_branch),
            PullDraftField::HeadBranch => Some(&mut self.head_branch),
        }
    }

    /// Returns an immutable reference to the specified draft text field.
    #[must_use]
    pub fn field_text(&self, field: PullDraftField) -> &str {
        match field {
            PullDraftField::None => "",
            PullDraftField::Title => &self.title,
            PullDraftField::Body => &self.body,
            PullDraftField::BaseBranch => &self.base_branch,
            PullDraftField::HeadBranch => &self.head_branch,
        }
    }
}

/// Ephemeral in-memory state for a single-use PR mutation preview and recovery banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullMutationPanelState {
    pub preparing: bool,
    pub confirming: bool,
    pub reconciling: bool,
    pub pending_request_id: Option<u64>,
    pub preview: Option<zeal_protocol::PendingPullPreview>,
    pub cancel_focused: bool,
    pub prepare_error: Option<String>,
    pub last_outcome: Option<zeal_protocol::PullMutationOutcome>,
    pub unresolved_unknown: bool,
    pub unresolved_repo: Option<(String, String)>,
    pub unresolved_pull: Option<zeal_protocol::PullKey>,
    pub unresolved_base: Option<String>,
    pub unresolved_head_owner: Option<String>,
    pub unresolved_head_repo: Option<String>,
    pub unresolved_head_branch: Option<String>,
    pub merge_method: zeal_protocol::PullMergeMethod,
}

impl Default for PullMutationPanelState {
    fn default() -> Self {
        Self {
            preparing: false,
            confirming: false,
            reconciling: false,
            pending_request_id: None,
            preview: None,
            cancel_focused: true,
            prepare_error: None,
            last_outcome: None,
            unresolved_unknown: false,
            unresolved_repo: None,
            unresolved_pull: None,
            unresolved_base: None,
            unresolved_head_owner: None,
            unresolved_head_repo: None,
            unresolved_head_branch: None,
            merge_method: zeal_protocol::PullMergeMethod::Merge,
        }
    }
}

impl PullMutationPanelState {
    /// Returns `true` when a confirmation preview or in-flight prepare is active.
    #[must_use]
    pub fn has_active_preview(&self) -> bool {
        self.preview.is_some() || self.preparing
    }

    /// Clears transient preview/error state while preserving `unresolved_unknown` tracking.
    pub fn clear_preview(&mut self) {
        self.preparing = false;
        self.confirming = false;
        self.pending_request_id = None;
        self.preview = None;
        self.cancel_focused = true;
        self.prepare_error = None;
    }
}

/// Ephemeral in-memory state for the Right Pane GitHub PR Review view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullReviewState {
    pub session_id: String,
    pub account_id: Option<String>,
    pub account_label: Option<String>,
    pub target: Option<zeal_protocol::ReviewTarget>,
    pub request_generation: u64,
    pub active_section: zeal_protocol::ReviewSection,
    pub checks: ReviewChecksPageState,
    pub discussion: ReviewDiscussionPageState,
    pub resolved_head_sha: Option<String>,
    pub expanded_check_ids: std::collections::BTreeSet<u64>,
    pub job_logs: std::collections::BTreeMap<(String, u64), ReviewJobLogState>,
    pub selected_feedback: Vec<zeal_protocol::FeedbackSourceId>,
    pub feedback: ReviewFeedbackPanelState,
    pub mutation: PullMutationPanelState,
    pub disconnected: bool,
    pub unlinked: bool,
    pub draft_mode: bool,
    pub draft_dirty: bool,
    pub draft_origin: Option<(String, String)>,
    pub draft_branch: Option<String>,
    pub draft: PullDraftState,
    pub return_to_review: Option<zeal_protocol::PullKey>,
    pub prior_return: PullReviewReturnSnapshot,
}

impl PullReviewState {
    /// Clears all private review payloads while preserving durable metadata & return target.
    pub fn clear_private_details(&mut self) {
        self.checks = ReviewChecksPageState::default();
        self.discussion = ReviewDiscussionPageState::default();
        self.resolved_head_sha = None;
        self.expanded_check_ids.clear();
        self.job_logs.clear();
        self.selected_feedback.clear();
        self.feedback = ReviewFeedbackPanelState::default();
        self.mutation.clear_preview();
    }
}

/// Latest verification or hook outcome recorded in the active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityVerification {
    pub label: String,
    pub detail: String,
    pub failed: bool,
}

/// Typed display row projected into the collapsible session Activity popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityRow {
    Status {
        kind: ActivityStatusKind,
        label: String,
        elapsed_secs: Option<u64>,
    },
    Checkout {
        project_name: String,
        branch: Option<String>,
        mode_label: String,
        path: String,
    },
    Changes {
        file_count: usize,
        added_lines: u32,
        removed_lines: u32,
        index_only_count: usize,
    },
    Terminal {
        running: bool,
    },
    PullRequest(ActivityPullOverview),
    LinkPr,
    Plan {
        completed: usize,
        total: usize,
        failed: usize,
        active_step: Option<String>,
    },
    Subagent {
        agent_id: String,
        session_id: String,
        label: String,
        backend: String,
        status: zeal_protocol::SubagentStatus,
        can_cancel: bool,
    },
    BackgroundTask {
        task_id: String,
        session_id: Option<String>,
        label: String,
        backend: String,
        status: TaskStatus,
        error: Option<String>,
        can_cancel: bool,
    },
    Tasks {
        completed: usize,
        total: usize,
        failed: usize,
    },
    Verification {
        label: String,
        detail: String,
        failed: bool,
    },
    ContextAndUsage {
        context_percent: Option<u8>,
        estimated_cost_label: Option<String>,
        tokens_summary: Option<String>,
    },
}

/// Interactive action triggered by a row or control inside the Activity popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityAction {
    OpenReview,
    OpenTerminal,
    OpenPull(String),
    ReviewPull(zeal_protocol::PullKey),
    LinkPull,
    TogglePlan,
    FocusAgent(String),
    CancelAgent {
        session_id: String,
        agent_id: String,
    },
    OpenTaskSession(String),
    CancelTask(String),
    Refresh,
}

/// The linked pull request shown in the Review header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPullBadge {
    pub key: zeal_protocol::PullKey,
    pub checks: PullChecksState,
    pub label: String,
}

/// Formats an elapsed duration in seconds compactly (`14s`, `2m 14s`, `1h 02m`).
#[must_use]
pub fn format_elapsed(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// Formats a token count compactly (`842`, `12.4k`, `1.2M`).
#[must_use]
pub fn format_token_count(tokens: u64) -> String {
    if tokens < 1_000 {
        format!("{tokens}")
    } else if tokens < 1_000_000 {
        format!("{:.1}k", (tokens as f64) / 1_000.0)
    } else {
        format!("{:.1}M", (tokens as f64) / 1_000_000.0)
    }
}

/// Complete pure UI state for the GPUI desktop shell.
#[derive(Debug)]
pub struct GuiState {
    pub workspace_root: String,
    pub state_dir: Option<std::path::PathBuf>,
    pub workspace_info: Option<WorkspaceInfoState>,
    pub active_session_id: Option<String>,
    pub awaiting_session_create: bool,
    pub awaiting_initial_workspace: bool,
    pub session_title: String,
    pub sessions: Vec<SessionSummary>,
    pub back_stack: Vec<String>,
    pub forward_stack: Vec<String>,
    pub active_backend: BackendKind,
    pub model: Option<String>,
    /// Most recent provider-reported model for this session (kept separate from `model`).
    pub model_report: Option<zeal_protocol::ModelReport>,
    /// Context limit the provider reported, with the backend and requested model
    /// it belongs to.
    pub reported_window: Option<(BackendKind, Option<String>, u64)>,
    pub acp_agent: Option<String>,
    pub reasoning_effort: Option<String>,
    pub available_backends: Vec<BackendAvailability>,
    pub provider_models: Vec<zeal_protocol::ProviderModels>,
    /// Every list the daemon sent. `provider_models` holds the ones for the chat's account.
    all_provider_models: Vec<zeal_protocol::ProviderModels>,
    /// CLI account folder of the chat, or `None` for the default account.
    pub account: Option<String>,
    pub autonomy_mode: AutonomyMode,
    pub checkout_mode: CheckoutMode,
    pub active_worktree_id: Option<String>,
    pub active_worktree_path: Option<String>,
    pub active_worktree_branch: Option<String>,
    /// The open branch and worktree picker.
    pub branch_picker: Option<crate::branch_picker::BranchPicker>,
    pub(crate) branch_picker_cache: crate::branch_picker::BranchPickerCache,
    pub worktree_pending: bool,
    pub pending_worktree_prompt: Option<PendingWorktreePrompt>,
    pub blocks: Vec<ChatBlock>,
    pub chat_scroll_state: ChatScrollState,
    /// Sequence of the keyboard-focused / revealed message target in the main transcript.
    pub focused_message_seq: Option<u64>,
    /// Sequence awaiting scroll reveal into the main transcript viewport.
    pub pending_source_reveal_seq: Option<u64>,
    /// Sequence currently displaying the brief subtle post-reveal highlight.
    pub highlighted_source_seq: Option<u64>,
    /// Timestamp when `highlighted_source_seq` started (used for ease-out fade).
    pub highlighted_source_at: Option<Instant>,
    pub streaming: bool,
    pub reply_reveal: Option<ReplyReveal>,
    /// Eased docking state for the main composer (centered launchpad vs. bottom pill).
    pub main_composer_dock: crate::anim::ComposerDockTransition,
    /// Eased docking state per Side Chat tab ID.
    pub side_composer_docks: HashMap<u64, crate::anim::ComposerDockTransition>,
    pub turn_started_at: Option<Instant>,
    pub thinking_started_at: Option<Instant>,
    pub(crate) thinking_durations: HashMap<u64, u64>,
    pub pending_approvals: VecDeque<PendingApproval>,
    /// Sessions currently observed as running a turn (for sidebar activity filtering).
    pub running_sessions: HashSet<String>,
    /// Sessions whose latest observed turn failed (kept visible when hiding completed chats).
    pub failed_sessions: HashSet<String>,
    /// Sessions with at least one pending permission request (kept visible when hiding completed chats).
    pub approval_sessions: HashSet<String>,
    /// Authoritative sidebar activity per session (owned by `zeal-core`, updated via
    /// `SessionList` and `SessionActivityChanged`, with local fallback for direct event tests).
    session_activities: HashMap<String, SessionActivity>,
    /// Unresolved permission request IDs per session so resolving one of multiple
    /// pending requests never clears `WaitingApproval` prematurely.
    pending_approval_ids: HashMap<String, HashSet<String>>,
    /// First instant each currently-`Working` session entered `Working` (keyed by
    /// session identity so reordering, pinning, or moving never restarts Breathe).
    working_session_started_at: HashMap<String, Instant>,
    /// Recently manually cancelled `(session_id, turn_seq)` pairs so the companion
    /// `TurnInterrupted` event emitted right after `TurnSummary { Cancelled }` stays `Idle`.
    cancelled_turn_seqs: HashMap<String, u64>,
    pub latest_verification: Option<ActivityVerification>,
    pub session_plan: SessionPlanState,
    pub session_subagents: Vec<zeal_protocol::SubagentSummary>,
    pub turn_outcome: SessionTurnOutcome,
    pub focused_agent_id: Option<String>,
    pub activity: ActivityState,
    pub selected_approval: usize,
    pub permission_review_open: bool,
    pub permission_modal_layout_dirty: bool,
    last_permission_viewport: Option<(u32, u32)>,
    pub last_permission_inline_cols: usize,
    pub last_permission_modal_cols: usize,
    pub last_permission_max_inline_lines: usize,
    pub trust_banner: Option<WorkspaceTrustBanner>,
    pub context_gauge: ContextGauge,
    pub context_ring: ContextRingState,
    pub composer_text: String,
    /// Composer caret and selection as `(anchor, head)`; see [`crate::text_cursor`].
    pub composer_selection: Option<(usize, usize)>,
    pub attached_files: Vec<AttachedFile>,
    pub mention_suggestions: Vec<MentionSuggestion>,
    pub mention_selected: usize,
    pub mention_query_in_flight: Option<String>,
    mention_query_session_id: Option<String>,
    pending_mention_queries: std::collections::VecDeque<(String, String)>,
    pub slash_open: bool,
    session_drafts: HashMap<String, ComposerDraft>,
    unassigned_draft: Option<ComposerDraft>,
    unassigned_adopted_by: Option<String>,
    pub autonomy_menu_open: bool,
    /// The composer's account menu.
    pub account_menu_open: bool,
    pub model_menu_open: bool,
    pub model_search_query: String,
    pub titlebar_renaming: bool,
    /// Whether the user has completed the one-time safety acknowledgment for
    /// switching into `AutonomyMode::AutoWorkspace`.
    pub auto_mode_acknowledged: bool,
    pub search_open: bool,
    pub search_query: String,
    pub search_results: Vec<SessionSearchMatch>,
    pub search_selected: usize,
    pub palette: CommandPaletteState,
    pub left_pane: LeftPaneState,
    pub projects_page: ProjectsPage,
    pub right_pane: RightPaneState,
    /// The session whose page the daemon was asked to send pictures of.
    browser_watching: Option<String>,
    /// The watched page is to be watched anew.
    browser_rewatch: bool,
    /// Settled logical size and display scale percent of the Browser page area.
    pub browser_pane: Option<(u32, u32, u16)>,
    /// Last browser pane size sent to the daemon, with its session.
    browser_sized: Option<(String, (u32, u32, u16))>,
    pub left_pane_open: bool,
    pub right_pane_open: bool,
    pub saved_panes_before_focus: Option<(bool, bool)>,
    pub input_focus: InputFocus,
    /// Focus target saved when opening the transient right-pane tool chooser.
    pub tool_chooser_return_focus: Option<InputFocus>,
    /// Open keyboard-accessible message actions menu target `(seq, display_text)`.
    pub message_menu: Option<(u64, String)>,
    pub focused_message_action: Option<MessageActionFocus>,
    pub copied_message: Option<CopiedMessageFeedback>,
    copied_message_generation: u64,
    pending_chat_file: Option<(u64, Option<usize>)>,
    next_file_request_id: u64,
    pending_file_requests: HashMap<u64, PendingFileRequest>,
    pub pending_confirmation: Option<PendingConfirmation>,
    /// Confirmed action whose result is not known yet.
    pub in_flight: Option<PendingConfirmation>,
    pub new_project_modal: NewProjectModalState,
    pub setup: SetupState,
    pub settings: SettingsViewState,
    pub connections: ConnectionsHubState,
    pub provider_login: ProviderLoginState,
    pending_connection_commands: Vec<ClientCommand>,
    pub(crate) pending_git_commands: Vec<ClientCommand>,
    pending_backend_commands: Vec<ClientCommand>,
    /// True when backend, model, or reasoning effort was changed while no session was active
    /// and must be synced once the in-flight `CreateSession` completes.
    pub pending_draft_backend_sync: bool,
    pub theme_preference: ThemePreference,
    pub system_dark: bool,
    pub theme_mode: ThemeMode,
    pub surface_style: SurfaceStyle,
    pub appearance: GuiAppearance,
    pub shortcuts: Shortcuts,
    pub last_seq: u64,
    pub replaying: bool,
    pub turn_timing: Option<ClientTurnTiming>,
    /// True when the latest session switch or creation failed before confirming a destination.
    pub session_switch_failed: bool,
    pub disconnected: Option<String>,
    /// Whether to offer the user to connect again.
    pub can_reconnect: bool,
    pub reconnecting: bool,
    /// Why the daemon said that it stops.
    pub daemon_stopping: Option<String>,
    /// Sessions where the user requested Stop and an authoritative ending has not arrived yet.
    pending_cancels: HashSet<String>,
    /// A retry or continuation was sent and has not started yet.
    pub recovery_sent: bool,
    pub queued_messages: QueuedMessages,
    pub pending_submission: Option<PendingSubmission>,
    pub backend_before_change: Option<BackendSnapshot>,
    /// Index of the block with the error of the turn that is ending.
    last_turn_error: Option<usize>,
    pub status_message: Option<String>,
    /// The notice about a newer version, until it is dismissed.
    pub update: Option<UpdateNotice>,
    /// The last thing the daemon said about new versions.
    pub update_result: Option<String>,
    pub update_check_pending: bool,
    update_state: Option<UpdateState>,
    /// The newer version of the last result.
    pub update_latest: Option<String>,
    pub build: BuildInfo,
    pub build_copied: bool,
    /// The version of the last notice, which is not shown a second time.
    announced_update: Option<String>,
    /// Last `(session_id, reason)` shown for `CheckpointFailed` to avoid repeating identical notices.
    last_checkpoint_failure: Option<(String, String)>,
    changes_generation: u64,
    changes_expected_summary: Option<(String, u64)>,
    /// Requested working-tree file diffs, as session, generation and path.
    changes_expected_detail: Vec<(String, u64, String)>,
    /// Open files whose diff is older than the last working-tree summary.
    changes_stale_details: Vec<String>,
    changes_trailing_refresh: bool,
    pub block_seqs: Vec<u64>,
    pub pulls: Vec<zeal_protocol::PullRecord>,
    pub pull_suggestions: Vec<zeal_protocol::PullSuggestion>,
    pub pull_discovery_enabled: bool,
    pub pull_origin: Option<(String, String)>,
    pub pull_branch: Option<String>,
    pub pull_discovery_outcome: Option<zeal_protocol::PullLookupOutcome>,
    pub link_pr_open: bool,
    pub link_pr_input: String,
    pub link_pr_preview: Option<zeal_protocol::PullKey>,
    pub link_pr_error: Option<String>,
    pulls_generation: u64,
    pulls_expected: Option<(String, u64)>,
    pull_review: Option<PullReviewState>,
    review_request_id: u64,
    review_generation: u64,
}

/// Action buttons exposed on copyable transcript messages and work disclosures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageActionKind {
    Copy,
    OpenInSideChat,
    /// Opens the nth web link of the message.
    Link(usize),
    /// Copies the destination of the nth web link of the message.
    CopyLink(usize),
    /// Copies the body of the nth code block of the message.
    CopyCode(usize),
    /// Toggles a completed turn's "Worked for" disclosure (`block_idx` is `fold.summary`).
    ToggleWork,
}

/// Which transcript message action currently holds keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageActionFocus {
    pub block_idx: usize,
    pub action: MessageActionKind,
}

/// Transient confirmation state shown after copying a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopiedMessageFeedback {
    pub block_idx: usize,
    pub seq: u64,
    pub generation: u64,
}

impl GuiState {
    /// Initializes a fresh launchpad state for `workspace_root`.
    #[must_use]
    pub fn new(workspace_root: String) -> Self {
        Self {
            workspace_root,
            state_dir: None,
            workspace_info: None,
            active_session_id: None,
            awaiting_session_create: false,
            awaiting_initial_workspace: false,
            session_title: "New chat".to_string(),
            sessions: Vec::new(),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            active_backend: BackendKind::Claude,
            model: None,
            model_report: None,
            reported_window: None,
            acp_agent: None,
            reasoning_effort: None,
            available_backends: Vec::new(),
            provider_models: Vec::new(),
            all_provider_models: Vec::new(),
            account: None,
            autonomy_mode: AutonomyMode::Supervised,
            checkout_mode: CheckoutMode::Local,
            active_worktree_id: None,
            active_worktree_path: None,
            active_worktree_branch: None,
            branch_picker: None,
            branch_picker_cache: crate::branch_picker::BranchPickerCache::default(),
            worktree_pending: false,
            pending_worktree_prompt: None,
            blocks: Vec::new(),
            chat_scroll_state: ChatScrollState::default(),
            focused_message_seq: None,
            pending_source_reveal_seq: None,
            highlighted_source_seq: None,
            highlighted_source_at: None,
            streaming: false,
            reply_reveal: None,
            main_composer_dock: crate::anim::ComposerDockTransition::new(
                crate::anim::ComposerDockMode::Launchpad,
            ),
            side_composer_docks: HashMap::new(),
            turn_started_at: None,
            thinking_started_at: None,
            thinking_durations: HashMap::new(),
            pending_approvals: VecDeque::new(),
            running_sessions: HashSet::new(),
            failed_sessions: HashSet::new(),
            approval_sessions: HashSet::new(),
            session_activities: HashMap::new(),
            pending_approval_ids: HashMap::new(),
            working_session_started_at: HashMap::new(),
            cancelled_turn_seqs: HashMap::new(),
            latest_verification: None,
            session_plan: SessionPlanState::default(),
            session_subagents: Vec::new(),
            turn_outcome: SessionTurnOutcome::Idle,
            focused_agent_id: None,
            activity: ActivityState::default(),
            selected_approval: 0,
            permission_review_open: false,
            permission_modal_layout_dirty: false,
            last_permission_viewport: None,
            last_permission_inline_cols: 72,
            last_permission_modal_cols: 72,
            last_permission_max_inline_lines: 12,
            trust_banner: None,
            context_gauge: ContextGauge::default(),
            context_ring: ContextRingState::default(),
            composer_text: String::new(),
            composer_selection: None,
            attached_files: Vec::new(),
            mention_suggestions: Vec::new(),
            mention_selected: 0,
            mention_query_in_flight: None,
            mention_query_session_id: None,
            pending_mention_queries: std::collections::VecDeque::new(),
            slash_open: false,
            session_drafts: HashMap::new(),
            unassigned_draft: None,
            unassigned_adopted_by: None,
            autonomy_menu_open: false,
            account_menu_open: false,
            model_menu_open: false,
            model_search_query: String::new(),
            titlebar_renaming: false,
            auto_mode_acknowledged: false,
            search_open: false,
            search_query: String::new(),
            search_results: Vec::new(),
            search_selected: 0,
            palette: CommandPaletteState::default(),
            left_pane: LeftPaneState::default(),
            projects_page: ProjectsPage::default(),
            right_pane: RightPaneState::default(),
            browser_watching: None,
            browser_rewatch: false,
            browser_pane: None,
            browser_sized: None,
            left_pane_open: false,
            right_pane_open: false,
            saved_panes_before_focus: None,
            input_focus: InputFocus::Composer,
            tool_chooser_return_focus: None,
            message_menu: None,
            focused_message_action: None,
            copied_message: None,
            copied_message_generation: 0,
            pending_chat_file: None,
            next_file_request_id: 1,
            pending_file_requests: HashMap::new(),
            pending_confirmation: None,
            in_flight: None,
            new_project_modal: NewProjectModalState::default(),
            setup: SetupState {
                selected_backend: BackendKind::Claude,
                selected_provider: LlmProviderKind::Anthropic,
                save_as_default: true,
                ..SetupState::default()
            },
            settings: SettingsViewState::default(),
            connections: ConnectionsHubState::new(),
            provider_login: ProviderLoginState::default(),
            pending_connection_commands: Vec::new(),
            pending_git_commands: Vec::new(),
            pending_backend_commands: Vec::new(),
            pending_draft_backend_sync: false,
            theme_preference: ThemePreference::Dark,
            system_dark: true,
            theme_mode: ThemeMode::Dark,
            surface_style: SurfaceStyle::Solid,
            appearance: GuiAppearance::default(),
            shortcuts: Shortcuts::default(),
            last_seq: 0,
            replaying: false,
            turn_timing: None,
            session_switch_failed: false,
            disconnected: None,
            can_reconnect: true,
            reconnecting: false,
            daemon_stopping: None,
            pending_cancels: HashSet::new(),
            recovery_sent: false,
            queued_messages: QueuedMessages::default(),
            pending_submission: None,
            backend_before_change: None,
            last_turn_error: None,
            status_message: None,
            update: None,
            update_result: None,
            update_check_pending: false,
            update_state: None,
            update_latest: None,
            build: BuildInfo::default(),
            build_copied: false,
            announced_update: None,
            last_checkpoint_failure: None,
            changes_generation: 0,
            changes_expected_summary: None,
            changes_expected_detail: Vec::new(),
            changes_stale_details: Vec::new(),
            changes_trailing_refresh: false,
            block_seqs: Vec::new(),
            pulls: Vec::new(),
            pull_suggestions: Vec::new(),
            pull_discovery_enabled: false,
            pull_origin: None,
            pull_branch: None,
            pull_discovery_outcome: None,
            link_pr_open: false,
            link_pr_input: String::new(),
            link_pr_preview: None,
            link_pr_error: None,
            pulls_generation: 0,
            pulls_expected: None,
            pull_review: None,
            review_request_id: 0,
            review_generation: 0,
        }
    }

    /// Initializes onboarding / project-picker state before a valid workspace is selected.
    #[must_use]
    pub fn new_without_workspace() -> Self {
        let mut state = Self::new(String::new());
        state.awaiting_initial_workspace = true;
        state
    }

    /// Returns `true` when a non-empty project workspace is currently selected.
    #[must_use]
    pub fn has_workspace(&self) -> bool {
        !self.workspace_root.trim().is_empty()
    }

    /// Returns up to `limit` unique, most recent non-archived sessions whose
    /// workspace is a valid project directory (never a home directory, filesystem
    /// root, or folder containing Zeal's state directory).
    #[must_use]
    pub fn recent_valid_project_sessions(&self, limit: usize) -> Vec<&SessionSummary> {
        let state_dir = self.state_dir.as_deref();
        let mut candidates: Vec<&SessionSummary> = self
            .sessions
            .iter()
            .filter(|s| {
                !s.archived
                    && !s.workspace_root.trim().is_empty()
                    && zeal_core::check_default_workspace(
                        std::path::Path::new(&s.workspace_root),
                        state_dir,
                    )
                    .is_ok()
            })
            .collect();
        candidates.sort_by_key(|s| std::cmp::Reverse((session_activity_ts(s), s.created_at)));

        let mut seen = Vec::new();
        let mut result = Vec::new();
        for session in candidates {
            if seen
                .iter()
                .any(|existing: &String| same_workspace(existing, &session.workspace_root))
            {
                continue;
            }
            seen.push(session.workspace_root.clone());
            result.push(session);
            if result.len() >= limit {
                break;
            }
        }
        result
    }

    /// Selects the most recent non-archived session with a valid project workspace,
    /// returning its session ID when one is available.
    pub fn select_initial_valid_workspace(&mut self) -> Option<String> {
        let best = self
            .recent_valid_project_sessions(1)
            .into_iter()
            .next()
            .map(|s| s.session_id.clone())?;
        self.reset_for_session(best.clone());
        Some(best)
    }

    /// Returns `true` while the conversation has no blocks and no pending approvals,
    /// so the centered launchpad canvas should be shown.
    #[must_use]
    pub fn is_launchpad(&self) -> bool {
        self.blocks.is_empty() && self.pending_approvals.is_empty()
    }

    /// Returns the composer dock transition state for Side Chat `tab_id`.
    #[must_use]
    pub fn side_composer_dock(&self, tab_id: u64) -> crate::anim::ComposerDockTransition {
        if let Some(dock) = self.side_composer_docks.get(&tab_id) {
            return *dock;
        }
        let mode = if self
            .right_pane
            .side(tab_id)
            .is_some_and(|s| !s.entries.is_empty())
        {
            crate::anim::ComposerDockMode::Docked
        } else {
            crate::anim::ComposerDockMode::Launchpad
        };
        crate::anim::ComposerDockTransition::new(mode)
    }

    /// Advances and settles main and side composer dock animations at `now`.
    /// Returns `true` if any dock transition is still animating.
    pub fn tick_composer_docks(&mut self, now: Instant) -> bool {
        let mut animating = self.main_composer_dock.is_animating(now);
        self.main_composer_dock.settle_if_done(now);
        let live_side_ids: Vec<u64> = self
            .right_pane
            .tab_entries
            .iter()
            .filter(|t| t.kind == crate::right_pane::RightPaneTab::SideChat)
            .map(|t| t.id)
            .collect();
        self.side_composer_docks
            .retain(|id, _| live_side_ids.contains(id));
        for dock in self.side_composer_docks.values_mut() {
            if dock.is_animating(now) {
                animating = true;
            }
            dock.settle_if_done(now);
        }
        animating
    }

    fn sync_main_composer_dock_after_event(&mut self) {
        let target = if self.is_launchpad() {
            crate::anim::ComposerDockMode::Launchpad
        } else {
            crate::anim::ComposerDockMode::Docked
        };
        if self.replaying {
            self.main_composer_dock.snap(target);
        } else if self.main_composer_dock.mode() != target {
            self.main_composer_dock.transition_to(
                target,
                Instant::now(),
                self.appearance.reduced_motion,
            );
        }
    }

    fn sync_all_side_composer_docks_snapped(&mut self) {
        let side_tabs: Vec<(u64, bool)> = self
            .right_pane
            .tab_entries
            .iter()
            .filter(|t| t.kind == crate::right_pane::RightPaneTab::SideChat)
            .map(|t| {
                let has_entries = self
                    .right_pane
                    .side(t.id)
                    .is_some_and(|s| !s.entries.is_empty());
                (t.id, has_entries)
            })
            .collect();
        self.side_composer_docks.clear();
        for (tab_id, has_entries) in side_tabs {
            let mode = if has_entries {
                crate::anim::ComposerDockMode::Docked
            } else {
                crate::anim::ComposerDockMode::Launchpad
            };
            self.side_composer_docks
                .insert(tab_id, crate::anim::ComposerDockTransition::new(mode));
        }
    }

    /// Returns the currently selected pending permission approval, if any.
    #[must_use]
    pub fn active_pending_approval(&self) -> Option<&PendingApproval> {
        self.pending_approvals.get(self.selected_approval)
    }

    /// Advances selection to the next queued permission approval and resets its review state.
    pub fn select_next_approval(&mut self) {
        if self.pending_approvals.len() > 1 {
            self.selected_approval = (self.selected_approval + 1) % self.pending_approvals.len();
            if let Some(active) = self.pending_approvals.get_mut(self.selected_approval) {
                active.inline_fully_visible = false;
                active.reviewed_in_modal = false;
            }
            self.permission_modal_layout_dirty = true;
        }
    }

    /// Moves selection to the previous queued permission approval and resets its review state.
    pub fn select_prev_approval(&mut self) {
        if self.pending_approvals.len() > 1 {
            self.selected_approval = (self.selected_approval + self.pending_approvals.len() - 1)
                % self.pending_approvals.len();
            if let Some(active) = self.pending_approvals.get_mut(self.selected_approval) {
                active.inline_fully_visible = false;
                active.reviewed_in_modal = false;
            }
            self.permission_modal_layout_dirty = true;
        }
    }

    /// Opens the full scrollable permission review modal for the active approval.
    pub fn open_permission_review(&mut self) {
        if let Some(active) = self.pending_approvals.get_mut(self.selected_approval) {
            active.reviewed_in_modal = false;
            self.permission_review_open = true;
            self.permission_modal_layout_dirty = true;
        }
    }

    /// Closes the permission review modal without deciding, returning to inline visibility gating.
    pub fn close_permission_review(&mut self) {
        self.permission_review_open = false;
        self.permission_modal_layout_dirty = false;
        if let Some(active) = self.pending_approvals.get_mut(self.selected_approval) {
            active.reviewed_in_modal = false;
        }
    }

    /// Consumes the modal layout-dirty flag. When `true`, the view must reset its
    /// `ScrollHandle`, skip completion checks for this frame, and schedule a post-layout frame.
    pub fn consume_permission_modal_layout_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.permission_modal_layout_dirty, false)
    }

    /// Updates inline visibility for the active pending approval based on current viewport geometry.
    /// Any viewport resize resets `reviewed_in_modal` and marks modal layout dirty (fail-closed).
    pub fn sync_permission_inline_viewport(
        &mut self,
        cols: usize,
        max_inline_lines: usize,
        viewport_px: (u32, u32),
    ) {
        self.last_permission_inline_cols = cols;
        self.last_permission_max_inline_lines = max_inline_lines;
        let resized = self.last_permission_viewport != Some(viewport_px);
        self.last_permission_viewport = Some(viewport_px);
        if let Some(active) = self.pending_approvals.get_mut(self.selected_approval) {
            if resized {
                active.reviewed_in_modal = false;
                if self.permission_review_open {
                    self.permission_modal_layout_dirty = true;
                }
            }
            if cols == 0 || max_inline_lines == 0 {
                active.inline_fully_visible = false;
            } else {
                let lines = wrapped_permission_full_lines(active, cols);
                active.inline_fully_visible = lines.len() <= max_inline_lines;
            }
        }
    }

    /// Updates modal review completion from the permission modal's post-layout scroll state.
    /// Guards against dirty/stale frames and GPUI's unlaid-out first frame (`viewport_height_px <= 0.0`).
    pub fn mark_permission_modal_viewport(
        &mut self,
        cols: usize,
        viewport_height_px: f32,
        scroll_offset_y: f32,
        max_scroll_y: f32,
    ) {
        self.last_permission_modal_cols = cols;
        if !self.permission_review_open
            || self.permission_modal_layout_dirty
            || cols == 0
            || viewport_height_px <= 0.0
        {
            return;
        }
        if let Some(active) = self.pending_approvals.get_mut(self.selected_approval) {
            let max_scroll = max_scroll_y.max(0.0);
            if (-scroll_offset_y) + 2.0 >= max_scroll {
                active.reviewed_in_modal = true;
            }
        }
    }

    /// Returns `true` when `request_id` may be approved with `scope`.
    #[must_use]
    pub fn can_approve_pending(
        &self,
        request_id: &str,
        scope: zeal_protocol::PermissionScope,
    ) -> bool {
        let Some(active) = self.active_pending_approval() else {
            return false;
        };
        if active.request_id != request_id {
            return false;
        }
        if scope == zeal_protocol::PermissionScope::Session && !active.allows_session() {
            return false;
        }
        active.inline_fully_visible || (self.permission_review_open && active.reviewed_in_modal)
    }

    /// Builds `ClientCommand::ApprovePermission` only when [`Self::can_approve_pending`] holds.
    #[must_use]
    pub fn approve_pending_command(
        &self,
        request_id: &str,
        scope: zeal_protocol::PermissionScope,
    ) -> Option<ClientCommand> {
        if !self.can_approve_pending(request_id, scope) {
            return None;
        }
        Some(ClientCommand::ApprovePermission {
            request_id: request_id.to_string(),
            scope,
        })
    }

    /// Builds `ClientCommand::DenyPermission` whenever `request_id` is pending, at every window size.
    #[must_use]
    pub fn deny_pending_command(&self, request_id: &str) -> Option<ClientCommand> {
        if !self
            .pending_approvals
            .iter()
            .any(|p| p.request_id == request_id)
        {
            return None;
        }
        Some(ClientCommand::DenyPermission {
            request_id: request_id.to_string(),
            reason: Some("denied in zeal-gui".to_string()),
        })
    }

    /// Returns `true` when the active session is already an untouched blank chat in
    /// `workspace_root` that "New chat" should reuse in place instead of spawning another.
    #[must_use]
    pub fn can_reuse_active_blank_session(&self, workspace_root: &str) -> bool {
        let Some(active_id) = self.active_session_id.as_deref() else {
            return false;
        };
        if self.awaiting_session_create
            || self.replaying
            || self.streaming
            || !same_workspace(&self.workspace_root, workspace_root)
            || self.has_user_message()
            || !self.blocks.is_empty()
            || !self.pending_approvals.is_empty()
            || self.active_worktree_id.is_some()
            || self.worktree_pending
            || !self.session_subagents.is_empty()
        {
            return false;
        }
        let is_default_title = self.session_title == zeal_core::DEFAULT_SESSION_TITLE
            || self.session_title == "New chat";
        if !is_default_title {
            return false;
        }
        self.sessions
            .iter()
            .find(|s| s.session_id == active_id)
            .is_none_or(|s| !s.pinned && !s.archived && s.title == zeal_core::DEFAULT_SESSION_TITLE)
    }

    /// Prepares UI state for a newly requested session (`+` button).
    pub fn begin_new_session(&mut self) {
        self.save_active_composer_draft();
        if let Some(current) = self.active_session_id.take() {
            self.back_stack.push(current);
        }
        self.forward_stack.clear();
        self.unassigned_adopted_by = None;
        self.leave_session();
        self.awaiting_session_create = true;
        self.pending_draft_backend_sync = false;
        self.backend_before_change = None;
        self.session_switch_failed = false;
        self.session_title = "New chat".to_string();
        self.blocks.clear();
        self.block_seqs.clear();
        self.thinking_durations.clear();
        self.main_composer_dock
            .snap(crate::anim::ComposerDockMode::Launchpad);
        self.side_composer_docks.clear();
        self.clear_source_reveal();
        self.reset_turn_progress();
        self.streaming = false;
        self.turn_started_at = None;
        self.thinking_started_at = None;
        self.pending_approvals.clear();
        self.latest_verification = None;
        self.selected_approval = 0;
        self.permission_review_open = false;
        self.session_plan.clear();
        self.session_subagents.clear();
        self.turn_outcome = SessionTurnOutcome::Idle;
        self.focused_agent_id = None;
        self.active_worktree_id = None;
        self.active_worktree_path = None;
        self.active_worktree_branch = None;
        self.worktree_pending = false;
        self.pending_worktree_prompt = None;
        self.context_gauge = ContextGauge::default();
        self.context_ring.reset();
        // New chats start on the default account.
        self.set_account(None);
        self.sync_context_window_for_active_model();
        self.load_unassigned_composer_draft();
        self.pending_file_requests.clear();
        self.pending_chat_file = None;
        self.autonomy_menu_open = false;
        self.account_menu_open = false;
        self.model_menu_open = false;
        self.model_search_query.clear();
        self.titlebar_renaming = false;
        self.search_open = false;
        self.right_pane.reset_session_views();
        self.settings.reset_for_session(false);
        self.last_seq = 0;
        self.replaying = false;
        self.turn_timing = None;
        self.status_message = None;
        self.last_checkpoint_failure = None;
        self.model_report = None;
        self.reported_window = None;
        self.focused_message_action = None;
        self.copied_message = None;
        self.invalidate_pulls();
        self.clear_active_review_for_session_switch();
    }

    /// Switches the active session and records history for `←` / `→` buttons.
    pub fn select_session(&mut self, session_id: String) {
        self.focus_composer();
        if self.active_session_id.as_deref() == Some(session_id.as_str()) {
            return;
        }
        if let Some(current) = self.active_session_id.clone() {
            self.back_stack.push(current);
        }
        self.forward_stack.clear();
        self.reset_for_session(session_id);
    }

    /// Navigates to the previous session in `back_stack`, returning its ID.
    pub fn navigate_back(&mut self) -> Option<String> {
        let prev = self.back_stack.pop()?;
        if let Some(current) = self.active_session_id.clone() {
            self.forward_stack.push(current);
        }
        self.reset_for_session(prev.clone());
        Some(prev)
    }

    /// Navigates to the next session in `forward_stack`, returning its ID.
    pub fn navigate_forward(&mut self) -> Option<String> {
        let next = self.forward_stack.pop()?;
        if let Some(current) = self.active_session_id.clone() {
            self.back_stack.push(current);
        }
        self.reset_for_session(next.clone());
        Some(next)
    }

    /// Keys must not reach the terminal or side chat of the next session, which gets no
    /// result of an action in this one either.
    fn leave_session(&mut self) {
        self.focus_composer();
        self.pending_confirmation = None;
        self.in_flight = None;
    }

    /// Sends keys to the composer.
    pub fn focus_composer(&mut self) {
        self.input_focus = InputFocus::Composer;
        self.search_open = false;
        self.autonomy_menu_open = false;
        self.model_menu_open = false;
        self.model_search_query.clear();
        self.branch_picker = None;
        self.titlebar_renaming = false;
        self.left_pane.close_thread_menu();
        self.left_pane.cancel_rename();
        self.focused_message_action = None;
    }

    /// Effective model requested for the next turn.
    ///
    /// Returns the explicit session selection if non-blank; otherwise, for `Native`,
    /// returns `[llm] default_model` once `config.toml` has loaded without errors.
    #[must_use]
    pub fn requested_model(&self) -> Option<&str> {
        if let Some(m) = zeal_protocol::explicit_model(self.model.as_deref()) {
            return Some(m);
        }
        if self.active_backend == BackendKind::Native
            && self.settings.config_loaded
            && self.settings.config_problem.is_none()
        {
            return zeal_protocol::explicit_model(Some(
                &self.settings.parsed_config.llm.default_model,
            ));
        }
        None
    }

    fn has_user_message(&self) -> bool {
        self.blocks
            .iter()
            .any(|block| matches!(block, ChatBlock::User(_)))
    }

    fn active_provider(&self) -> Option<ProviderId> {
        ProviderId::for_route(
            self.active_backend,
            self.requested_model(),
            self.acp_agent.as_deref(),
            &self.settings.parsed_config,
        )
    }

    /// What an empty chat shows when it cannot start on its provider.
    #[must_use]
    pub fn provider_off_notice(&self) -> Option<String> {
        let config = &self.settings.parsed_config;
        if !self.settings.config_loaded || self.has_user_message() {
            return None;
        }
        let off = self
            .active_provider()
            .filter(|id| !config.providers.is_enabled(id))?;
        let rows = provider_rows(
            &self.available_backends,
            &self.settings.provider_keys,
            config,
            &self.setup.provider_health,
        );
        Some(if rows.iter().any(|row| row.ready && row.enabled) {
            format!(
                "{} is off for new chats. Choose a model or open Settings.",
                crate::actions::sanitize_single_line(&off.label())
            )
        } else {
            "Every connected provider is off for new chats. Turn one on in Settings.".to_string()
        })
    }

    /// Turning a provider on saves at once. Turning it off asks first.
    pub fn toggle_provider(&mut self, provider: &ProviderId) -> Option<ClientCommand> {
        let config = &self.settings.parsed_config;
        if !config.providers.is_enabled(provider) {
            return self
                .settings
                .build_set_provider_enabled_command(provider, true);
        }
        let rows = provider_rows(
            &self.available_backends,
            &self.settings.provider_keys,
            config,
            &self.setup.provider_health,
        );
        let notes = disable_notes(provider, &rows, config);
        self.request_confirmation(PendingConfirmation::DisableProvider {
            provider: provider.clone(),
            notes,
        });
        None
    }

    /// Truthful model identity for the active session, combining selection and report.
    #[must_use]
    pub fn model_identity(&self) -> zeal_protocol::ModelIdentity<'_> {
        zeal_protocol::identify_model(
            self.active_backend,
            self.requested_model(),
            self.model_report.as_ref(),
        )
    }

    /// Returns the provider-grouped models visible in the composer model selector popup.
    #[must_use]
    pub fn visible_model_groups(&self) -> Vec<ProviderGroup> {
        self.model_groups_for(
            self.active_backend,
            self.requested_model(),
            self.acp_agent.as_deref(),
        )
    }

    fn cli_account_usable(&self, backend: BackendKind, acp_agent: Option<&str>) -> bool {
        let Some(entry) = self.setup.cli_health(backend, acp_agent) else {
            return backend == BackendKind::Acp;
        };
        if matches!(entry.status, ProviderHealthStatus::Unavailable { .. }) {
            return false;
        }
        // ACP has no standard account probe. Honor explicit failures when supplied.
        if backend == BackendKind::Acp {
            return !matches!(
                entry.sign_in,
                Some(CliSignIn::SignedOut | CliSignIn::Expired)
            );
        }
        matches!(entry.sign_in, Some(CliSignIn::SignedIn { .. }))
            || entry
                .named_accounts
                .iter()
                .any(|account| matches!(account.sign_in, Some(CliSignIn::SignedIn { .. })))
    }

    fn model_groups_for(
        &self,
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> Vec<ProviderGroup> {
        let config = &self.settings.parsed_config;
        let offered = |id: Option<ProviderId>| id.is_none_or(|id| config.providers.is_enabled(&id));
        let keys: Vec<ProviderKeyStatus> = self
            .settings
            .provider_keys
            .iter()
            .filter(|k| {
                k.source != ApiKeySource::None
                    && offered(Some(ProviderId::Native(k.provider)))
                    && !matches!(
                        self.setup.native_health(k.provider).map(|e| &e.status),
                        Some(ProviderHealthStatus::Unavailable { .. })
                    )
            })
            .cloned()
            .collect();
        let backends: Vec<BackendAvailability> = self
            .available_backends
            .iter()
            .filter(|b| {
                b.available
                    && b.backend != BackendKind::Native
                    && offered(ProviderId::for_route(
                        b.backend,
                        None,
                        b.acp_agent.as_deref(),
                        config,
                    ))
                    && self.cli_account_usable(b.backend, b.acp_agent.as_deref())
            })
            .cloned()
            .collect();
        let mut groups = visible_provider_groups(
            &keys,
            &backends,
            &self.provider_models,
            backend,
            model,
            acp_agent,
        );
        if self.settings.config_loaded && self.settings.config_problem.is_none() {
            let default = config.llm.default_model.as_str();
            for spec in groups.iter_mut().flat_map(|g| &mut g.models) {
                if model_matches_active(spec, BackendKind::Native, Some(default), None) {
                    spec.tag = Some("Default");
                }
            }
        }
        groups
    }

    /// What the picker says beside a provider's name, most urgent first.
    #[must_use]
    pub fn group_note(&self, brand: ProviderBrand) -> Option<&'static str> {
        let cli = match brand {
            ProviderBrand::ClaudeCode => Some(BackendKind::Claude),
            ProviderBrand::Codex => Some(BackendKind::Codex),
            _ => None,
        };
        if let Some(backend) = cli {
            match self.cli_sign_in(backend) {
                Some(CliSignIn::SignedOut) => return Some("Signed out"),
                Some(CliSignIn::Expired) => return Some("Sign in again"),
                _ => {}
            }
        }
        let connected = match brand {
            ProviderBrand::Anthropic => self.has_api_key(LlmProviderKind::Anthropic),
            ProviderBrand::Gemini => self.has_api_key(LlmProviderKind::Gemini),
            ProviderBrand::OpenAi => self.has_api_key(LlmProviderKind::OpenAi),
            ProviderBrand::ClaudeCode | ProviderBrand::Codex => self
                .available_backends
                .iter()
                .any(|b| Some(b.backend) == cli && b.available),
            ProviderBrand::Acp => return None,
        };
        if !connected {
            return Some("Not set up");
        }
        let catalog = match crate::models::API_BRANDS
            .iter()
            .find(|(_, api)| *api == brand)
        {
            Some(&(provider, _)) => crate::models::api_catalog(&self.provider_models, provider),
            None => self
                .provider_models
                .iter()
                .find(|p| Some(p.backend) == cli)
                .map(|p| &p.catalog),
        };
        match catalog {
            Some(zeal_protocol::ModelCatalog::Live { .. }) => None,
            // An empty API list keeps the suggestions, an empty CLI list has none.
            Some(zeal_protocol::ModelCatalog::Empty) if cli.is_some() => None,
            Some(zeal_protocol::ModelCatalog::Stale { .. }) => Some("May be out of date"),
            Some(
                zeal_protocol::ModelCatalog::Empty
                | zeal_protocol::ModelCatalog::Unsupported
                | zeal_protocol::ModelCatalog::Failed,
            )
            | None => Some("Suggested"),
        }
    }

    /// Whether an API connection that is in use has not reported its models yet.
    #[must_use]
    pub fn api_models_unchecked(&self) -> bool {
        crate::models::API_BRANDS.iter().any(|&(provider, _)| {
            self.has_api_key(provider)
                && self
                    .settings
                    .parsed_config
                    .providers
                    .is_enabled(&ProviderId::Native(provider))
                && crate::models::api_catalog(&self.provider_models, provider).is_none()
        })
    }

    fn has_api_key(&self, provider: LlmProviderKind) -> bool {
        self.settings
            .provider_keys
            .iter()
            .any(|k| k.provider == provider && k.source != ApiKeySource::None)
    }

    /// Providers the user left on that the picker cannot use yet. `api_only` leaves
    /// out the CLIs, for side chats. ACP agents are optional, so they never count.
    #[must_use]
    pub fn missing_providers(&self, api_only: bool) -> Vec<ProviderBrand> {
        if !self.settings.config_loaded || self.available_backends.is_empty() {
            return Vec::new();
        }
        let config = &self.settings.parsed_config;
        ProviderBrand::ORDER
            .into_iter()
            .filter(|&brand| {
                let (id, usable) = match brand {
                    ProviderBrand::Anthropic => self.api_usable(LlmProviderKind::Anthropic),
                    ProviderBrand::Gemini => self.api_usable(LlmProviderKind::Gemini),
                    ProviderBrand::OpenAi => self.api_usable(LlmProviderKind::OpenAi),
                    ProviderBrand::ClaudeCode | ProviderBrand::Codex if !api_only => {
                        let backend = if brand == ProviderBrand::Codex {
                            BackendKind::Codex
                        } else {
                            BackendKind::Claude
                        };
                        let signed_in = !matches!(
                            self.cli_sign_in(backend),
                            Some(CliSignIn::SignedOut | CliSignIn::Expired)
                        );
                        (
                            ProviderId::for_route(backend, None, None, config),
                            signed_in && self.cli_backend_launchable(backend, None),
                        )
                    }
                    ProviderBrand::ClaudeCode | ProviderBrand::Codex | ProviderBrand::Acp => {
                        return false;
                    }
                };
                !usable && id.is_none_or(|id| config.providers.is_enabled(&id))
            })
            .collect()
    }

    fn api_usable(&self, provider: LlmProviderKind) -> (Option<ProviderId>, bool) {
        (
            Some(ProviderId::Native(provider)),
            self.has_api_key(provider),
        )
    }

    fn side_default_target(&self) -> zeal_protocol::SideChatTarget {
        if self.settings.config_loaded
            && self.settings.config_problem.is_none()
            && let Some(model) = zeal_protocol::explicit_model(
                self.settings.parsed_config.side_chat.model.as_deref(),
            )
        {
            return zeal_protocol::SideChatTarget {
                backend: BackendKind::Native,
                model: Some(model.to_string()),
                acp_agent: None,
                reasoning_effort: None,
            };
        }
        zeal_protocol::SideChatTarget {
            backend: self.active_backend,
            model: self.requested_model().map(str::to_string),
            acp_agent: self.acp_agent.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
        }
    }

    /// Returns the effective route for side chat tab `tab_id`.
    #[must_use]
    pub fn side_target(&self, tab_id: u64) -> zeal_protocol::SideChatTarget {
        self.right_pane
            .side(tab_id)
            .and_then(|s| s.target.clone())
            .unwrap_or_else(|| self.side_default_target())
    }

    /// Pins open side chats that have no explicit target yet to the current default.
    pub fn pin_side_targets(&mut self) {
        let default = self.side_default_target();
        self.right_pane.pin_side_targets(&default);
    }

    /// Returns the provider-grouped models visible in the model picker for side chat `tab_id`.
    #[must_use]
    pub fn side_model_groups(&self, tab_id: u64) -> Vec<ProviderGroup> {
        let target = self.side_target(tab_id);
        self.model_groups_for(
            target.backend,
            target.model.as_deref(),
            target.acp_agent.as_deref(),
        )
    }

    /// Resolves the [`ModelSpec`] for side chat tab `tab_id`.
    #[must_use]
    pub fn side_model_spec(&self, tab_id: u64) -> ModelSpec {
        let target = self.side_target(tab_id);
        let groups = self.side_model_groups(tab_id);
        let catalog =
            crate::models::curated_catalog(&self.available_backends, &self.provider_models);
        resolve_active_model(
            &groups,
            target.backend,
            target.model.as_deref(),
            target.acp_agent.as_deref(),
            &catalog,
        )
    }

    /// Returns the effective [`ReasoningLevel`] displayed for side chat tab `tab_id`.
    #[must_use]
    pub fn side_reasoning_level(&self, tab_id: u64) -> Option<ReasoningLevel> {
        let target = self.side_target(tab_id);
        let spec = self.side_model_spec(tab_id);
        effective_reasoning_level(&spec, target.reasoning_effort.as_deref())
    }

    /// Sets the model for side chat tab `tab_id` without touching the main session.
    pub fn select_side_model(&mut self, tab_id: u64, spec: &ModelSpec) -> Result<(), String> {
        if spec.backend != BackendKind::Native {
            return Err(
                "Side chat runs on API models only. Choose an Anthropic, OpenAI or Gemini API model."
                    .to_string(),
            );
        }
        let current = self.side_target(tab_id);
        if crate::models::is_current_selection(
            spec,
            current.backend,
            current.model.as_deref(),
            current.acp_agent.as_deref(),
            current.reasoning_effort.as_deref(),
        ) {
            // Picking the inherited model is still a choice that later defaults must not change.
            if let Some(side) = self.right_pane.side_mut(tab_id) {
                side.target = Some(current);
            }
            return Ok(());
        }
        let clamped =
            crate::models::reasoning_for_selection(spec, self.side_reasoning_level(tab_id));
        let wire_effort = clamped.map(|lvl| lvl.as_wire_str().to_string());
        let wire_model = (!spec.id.is_empty()).then(|| spec.id.clone());
        if let Some(side) = self.right_pane.side_mut(tab_id) {
            side.target = Some(zeal_protocol::SideChatTarget {
                backend: spec.backend,
                model: wire_model,
                acp_agent: spec.acp_agent.clone(),
                reasoning_effort: wire_effort,
            });
        }
        Ok(())
    }

    /// Sets the reasoning level for side chat tab `tab_id` without touching the main session.
    pub fn set_side_reasoning(&mut self, tab_id: u64, level: Option<ReasoningLevel>) {
        let mut target = self.side_target(tab_id);
        target.reasoning_effort = level.map(|lvl| lvl.as_wire_str().to_string());
        if let Some(side) = self.right_pane.side_mut(tab_id) {
            side.target = Some(target);
        }
    }

    /// Returns the status notices shown below the model list for model discovery, for
    /// visible provider groups only: Claude, Codex, then the API connections.
    #[must_use]
    pub fn catalog_notices(&self) -> Vec<&'static str> {
        let visible = self.visible_model_groups();
        let mut notices = Vec::new();
        for (brand, backend) in [
            (
                crate::models::ProviderBrand::ClaudeCode,
                BackendKind::Claude,
            ),
            (crate::models::ProviderBrand::Codex, BackendKind::Codex),
        ] {
            if !visible.iter().any(|g| g.brand == brand) {
                continue;
            }
            let catalog = self
                .provider_models
                .iter()
                .find(|p| p.backend == backend)
                .map(|p| &p.catalog);
            // No check runs until the CLI is ready, and the group header says why.
            if catalog.is_none() && self.group_note(brand) != Some("Suggested") {
                continue;
            }
            let notice = match (backend, catalog) {
                (_, Some(zeal_protocol::ModelCatalog::Live { .. })) => None,
                (BackendKind::Claude, Some(zeal_protocol::ModelCatalog::Stale { .. })) => {
                    Some("Claude Code list may be out of date.")
                }
                (BackendKind::Claude, Some(zeal_protocol::ModelCatalog::Empty)) => {
                    Some("Claude Code reported no models.")
                }
                (BackendKind::Claude, Some(zeal_protocol::ModelCatalog::Unsupported)) => Some(
                    "Suggested Claude aliases. This CLI can't list your models. Search to enter another ID.",
                ),
                (BackendKind::Claude, Some(zeal_protocol::ModelCatalog::Failed)) => Some(
                    "Suggested Claude aliases. Couldn't load your models. Search to enter another ID.",
                ),
                (BackendKind::Claude, None) => Some("Suggested Claude aliases. Not checked yet."),
                (BackendKind::Codex, Some(zeal_protocol::ModelCatalog::Stale { .. })) => {
                    Some("Codex list may be out of date.")
                }
                (BackendKind::Codex, Some(zeal_protocol::ModelCatalog::Empty)) => {
                    Some("Codex reported no models.")
                }
                (BackendKind::Codex, Some(zeal_protocol::ModelCatalog::Unsupported)) => {
                    Some("Suggested Codex models. This CLI can't list yours.")
                }
                (BackendKind::Codex, Some(zeal_protocol::ModelCatalog::Failed)) => {
                    Some("Suggested Codex models. Couldn't load yours.")
                }
                (BackendKind::Codex, None) => Some("Suggested Codex models. Not checked yet."),
                _ => None,
            };
            if let Some(text) = notice {
                notices.push(text);
            }
        }
        let (mut listed, mut suggested) = (false, false);
        for (provider, brand) in crate::models::API_BRANDS {
            if !self.has_api_key(provider) || !visible.iter().any(|g| g.brand == brand) {
                continue;
            }
            match crate::models::api_catalog(&self.provider_models, provider) {
                Some(
                    zeal_protocol::ModelCatalog::Live { .. }
                    | zeal_protocol::ModelCatalog::Stale { .. },
                ) => listed = true,
                _ => suggested = true,
            }
        }
        // One line, so that the notices do not crowd out the model list.
        notices.extend(match (listed, suggested) {
            (true, false) => Some("Listed API models aren't checked for access."),
            (false, true) => Some("Suggested API models. Search provider/model for others."),
            (true, true) => Some("API access isn't checked. Search provider/model for others."),
            (false, false) => None,
        });
        notices
    }

    /// Resolves the [`ModelSpec`] for the active session's backend/model/acp_agent.
    #[must_use]
    pub fn active_model_spec(&self) -> ModelSpec {
        let groups = self.visible_model_groups();
        let catalog =
            crate::models::curated_catalog(&self.available_backends, &self.provider_models);
        let mut spec = resolve_active_model(
            &groups,
            self.active_backend,
            self.requested_model(),
            self.acp_agent.as_deref(),
            &catalog,
        );
        if spec.is_provider_default()
            && let zeal_protocol::ModelIdentity::DefaultConfirmed { model } = self.model_identity()
            && let Some(matched) = catalog.iter().find(|entry| {
                entry.backend == self.active_backend && zeal_protocol::same_model(&entry.id, model)
            })
        {
            spec.supported_reasoning = matched.supported_reasoning.clone();
            spec.unset_display_reasoning = matched.unset_display_reasoning;
            spec.context_window_tokens = matched.context_window_tokens;
        }
        spec
    }

    /// Pure presentation model for the composer model trigger button.
    #[must_use]
    pub fn model_trigger(&self) -> ModelTrigger {
        if self.active_backend == BackendKind::Acp {
            let spec = self.active_model_spec();
            return ModelTrigger {
                name: spec.display_name,
                note: None,
                tooltip: "Select model & reasoning mode".to_string(),
            };
        }
        let catalog =
            crate::models::curated_catalog(&self.available_backends, &self.provider_models);
        let display_for = |id: &str| -> String {
            catalog
                .iter()
                .find(|entry| entry.backend == self.active_backend && entry.id == id)
                .or_else(|| {
                    catalog.iter().find(|entry| {
                        entry.backend == self.active_backend
                            && zeal_protocol::same_model(&entry.id, id)
                    })
                })
                .map_or_else(|| id.to_string(), |entry| entry.display_name.clone())
        };
        let is_native_config_default = self.active_backend == BackendKind::Native
            && zeal_protocol::explicit_model(self.model.as_deref()).is_none()
            && self.requested_model().is_some();
        let prefix = if is_native_config_default {
            "Default from config.toml. "
        } else {
            ""
        };
        match self.model_identity() {
            zeal_protocol::ModelIdentity::Default => ModelTrigger {
                name: self.active_model_spec().display_name,
                note: None,
                tooltip: format!(
                    "{prefix}Provider default. The provider has not reported a model yet."
                ),
            },
            zeal_protocol::ModelIdentity::DefaultConfirmed { model } => ModelTrigger {
                name: display_for(model),
                note: Some("default".to_string()),
                tooltip: format!("{prefix}Provider default. Last answered by `{model}`."),
            },
            zeal_protocol::ModelIdentity::Requested { model } => ModelTrigger {
                name: display_for(model),
                note: None,
                tooltip: format!("{prefix}Requested `{model}`. Not confirmed yet."),
            },
            zeal_protocol::ModelIdentity::Confirmed { model } => ModelTrigger {
                name: display_for(model),
                note: None,
                tooltip: format!("{prefix}Last answered by `{model}`."),
            },
            zeal_protocol::ModelIdentity::AnsweredBy { requested, model } => ModelTrigger {
                name: display_for(requested),
                note: Some(format!("→ {model}")),
                tooltip: format!(
                    "{prefix}Requested `{requested}`. Last answered by `{model}`. The next turn requests `{requested}`."
                ),
            },
        }
    }

    /// Presentation model for the side-chat model trigger (selection only; side chat turns
    /// are not confirmed by main-session reports).
    #[must_use]
    pub fn side_chat_model_trigger(&self, tab_id: u64) -> ModelTrigger {
        let target = self.side_target(tab_id);
        let spec = self.side_model_spec(tab_id);
        let requested = zeal_protocol::explicit_model(target.model.as_deref());
        let name = if target.backend == BackendKind::Acp {
            spec.display_name.clone()
        } else if let Some(requested) = requested {
            let catalog =
                crate::models::curated_catalog(&self.available_backends, &self.provider_models);
            catalog
                .iter()
                .find(|entry| {
                    entry.backend == target.backend
                        && zeal_protocol::same_model(&entry.id, requested)
                })
                .map_or_else(|| requested.to_string(), |entry| entry.display_name.clone())
        } else {
            spec.display_name.clone()
        };
        let tooltip = if target.backend != BackendKind::Native {
            "Side chat runs on API models only. Choose an Anthropic, OpenAI or Gemini API model for this side chat.".to_string()
        } else if let Some(requested) = requested {
            format!("Requested `{requested}`.")
        } else {
            "Provider default.".to_string()
        };
        ModelTrigger {
            name,
            note: None,
            tooltip,
        }
    }

    /// Builds `CreateSession` using only the current UI selection (never launch flags).
    #[must_use]
    pub fn new_session_command(&self, workspace_root: String) -> ClientCommand {
        ClientCommand::CreateSession {
            account: None,
            workspace_root,
            title: None,
            backend: Some(self.active_backend),
            model: zeal_protocol::explicit_model(self.model.as_deref()).map(ToString::to_string),
            autonomy_mode: Some(self.autonomy_mode),
            acp_agent: self.acp_agent.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
        }
    }

    /// Returns the effective [`ReasoningLevel`] displayed for the active model.
    #[must_use]
    pub fn active_reasoning_level(&self) -> Option<ReasoningLevel> {
        let spec = self.active_model_spec();
        effective_reasoning_level(&spec, self.reasoning_effort.as_deref())
    }

    /// The effort that picking `spec` sends. A CLI gets only what the user chose, so a
    /// displayed default never turns into an override there.
    #[must_use]
    pub fn effort_for_switch(&self, spec: &ModelSpec) -> Option<ReasoningLevel> {
        let current = if matches!(spec.backend, BackendKind::Claude | BackendKind::Codex) {
            self.reasoning_effort
                .as_deref()
                .and_then(ReasoningLevel::from_wire_str)
        } else {
            self.active_reasoning_level()
        };
        crate::models::reasoning_for_selection(spec, current)
    }

    /// Sets the gauge's limit: what the provider reported, else the catalog's, else `0`.
    pub fn sync_context_window_for_active_model(&mut self) {
        let reported = self
            .reported_window
            .as_ref()
            .filter(|(backend, model, _)| {
                *backend == self.active_backend
                    && zeal_protocol::explicit_model(model.as_deref()) == self.requested_model()
            })
            .map(|(_, _, limit)| *limit);
        self.context_gauge.window_tokens =
            reported.unwrap_or_else(|| self.active_model_spec().context_window_tokens);
    }

    /// Snapshot of the current session's context window usage and limit.
    #[must_use]
    pub fn context_breakdown(&self) -> ContextBreakdown {
        self.context_gauge.breakdown()
    }

    /// Whether the composer context-ring popover should currently be displayed.
    #[must_use]
    pub fn context_ring_popover_open(&self) -> bool {
        self.context_ring.is_open()
            && !self.model_menu_open
            && !self.autonomy_menu_open
            && self.branch_picker.is_none()
            && !self.slash_open
            && self.mention_suggestions.is_empty()
            && !self.settings.open
            && !self.connections.open
            && !self.palette.is_open()
            && !self.permission_review_open
            && !self.setup.open
            && self.pending_confirmation.is_none()
    }

    /// Updates pointer hover state for the context ring.
    pub fn set_context_ring_hovered(&mut self, hovered: bool) -> bool {
        self.context_ring.set_hovered(hovered)
    }

    /// Updates keyboard focus state for the context ring.
    pub fn set_context_ring_focused(&mut self, focused: bool) -> bool {
        self.context_ring.set_focused(focused)
    }

    /// Toggles the context ring popover while focused.
    pub fn toggle_context_ring_popover(&mut self) -> bool {
        self.context_ring.toggle()
    }

    /// Dismisses the context ring popover on Escape if currently visible.
    pub fn handle_context_ring_escape(&mut self) -> bool {
        if !self.context_ring_popover_open() {
            return false;
        }
        self.context_ring.dismiss_escape()
    }

    /// Opens or closes the thread search, which takes the keys while it is open.
    pub fn toggle_search(&mut self) {
        if self.search_open {
            self.focus_composer();
        } else {
            self.search_open = true;
            self.autonomy_menu_open = false;
            self.model_menu_open = false;
            self.input_focus = InputFocus::Search;
        }
    }

    /// Where the next key goes. A focused input that is not visible gets none.
    #[must_use]
    pub fn key_target(&self) -> KeyTarget {
        let shows = |tab| self.right_pane_open && self.right_pane.is_showing_tab(tab);
        if self.pending_confirmation.is_some() {
            return KeyTarget::Confirmation;
        }
        if self.setup.open && self.pending_approvals.is_empty() {
            return KeyTarget::Onboarding;
        }
        if self.new_project_modal.open {
            return KeyTarget::NewProjectModal;
        }
        if self.permission_review_open && self.active_pending_approval().is_some() {
            return KeyTarget::PermissionReview;
        }
        if self.connections.open {
            return KeyTarget::Connections;
        }
        if self.settings.open {
            return KeyTarget::Settings;
        }
        if self.palette.is_open() {
            return KeyTarget::Palette;
        }
        if self.branch_picker.is_some() {
            return KeyTarget::BranchPicker;
        }
        if self.model_menu_open {
            return KeyTarget::ModelSearch;
        }
        if self.right_pane.tool_chooser.open {
            return KeyTarget::RightToolChooser;
        }
        match self.input_focus {
            InputFocus::Terminal if shows(RightPaneTab::Terminal) => KeyTarget::Terminal,
            InputFocus::BrowserAddress if shows(RightPaneTab::Browser) => KeyTarget::BrowserAddress,
            InputFocus::BrowserPage
                if shows(RightPaneTab::Browser)
                    && self.right_pane.browser.sub_tab == BrowserSubTab::Page =>
            {
                KeyTarget::BrowserPage
            }
            InputFocus::SideChatInput if shows(RightPaneTab::SideChat) => KeyTarget::SideChat,
            InputFocus::Conversation if self.can_focus_conversation() => KeyTarget::Conversation,
            InputFocus::Search if self.search_open => KeyTarget::Search,
            InputFocus::ThreadFilter if self.left_pane_open => KeyTarget::ThreadFilter,
            InputFocus::ThreadRename
                if (self.left_pane_open || self.titlebar_renaming)
                    && self.left_pane.renaming_session_id.is_some() =>
            {
                KeyTarget::ThreadRename
            }
            InputFocus::ProjectRename
                if self.left_pane_open && self.left_pane.renaming_project_workspace.is_some() =>
            {
                KeyTarget::ProjectRename
            }
            InputFocus::LinkPrInput if self.link_pr_visible() => KeyTarget::LinkPrInput,
            InputFocus::ActivityPanel if self.activity.is_expanded() => KeyTarget::ActivityPanel,
            InputFocus::ActivityTrigger => KeyTarget::ActivityTrigger,
            InputFocus::PullReview if self.pull_review.is_some() => KeyTarget::PullReview,
            InputFocus::MessageAction
                if !self.is_launchpad()
                    && self
                        .focused_message_action
                        .is_some_and(|f| self.is_message_action_valid(f)) =>
            {
                KeyTarget::MessageAction
            }
            _ => KeyTarget::Composer,
        }
    }

    /// Computes whether the active launch options supply a usable agent backend.
    #[must_use]
    pub fn has_explicit_usable_agent(&self) -> bool {
        let Some(backend) = self.setup.launch_backend else {
            return false;
        };
        match backend {
            BackendKind::Native => {
                let model = self
                    .setup
                    .launch_model
                    .as_deref()
                    .unwrap_or(self.settings.parsed_config.llm.default_model.as_str());
                let provider = model_provider_for_id(model);
                self.native_provider_configured(provider)
            }
            BackendKind::Claude | BackendKind::Codex => {
                self.cli_backend_launchable(backend, None) && !self.cli_signed_out(backend)
            }
            BackendKind::Acp => {
                let agent = self
                    .setup
                    .launch_acp_agent
                    .as_deref()
                    .unwrap_or(self.settings.parsed_config.acp.default_agent.as_str());
                self.cli_backend_launchable(BackendKind::Acp, Some(agent))
            }
            BackendKind::Echo => true,
        }
    }

    /// Returns `true` if the CLI reported that nobody is signed in. An expired or
    /// unverified sign-in may continue: it can outlast a sign-in done in a terminal.
    fn cli_signed_out(&self, backend: BackendKind) -> bool {
        matches!(backend, BackendKind::Claude | BackendKind::Codex)
            && self
                .setup
                .cli_health(backend, None)
                .is_some_and(|entry| entry.sign_in == Some(CliSignIn::SignedOut))
    }

    /// Returns `true` if a CLI/ACP backend is locally executable/launchable
    /// (even if authentication is unverified).
    #[must_use]
    pub fn cli_backend_launchable(&self, backend: BackendKind, acp_agent: Option<&str>) -> bool {
        if let Some(entry) = self.setup.cli_health(backend, acp_agent) {
            return !matches!(entry.status, ProviderHealthStatus::Unavailable { .. });
        }
        self.available_backends.iter().any(|b| {
            b.available
                && b.backend == backend
                && if backend == BackendKind::Acp {
                    b.acp_agent.as_deref() == acp_agent
                } else {
                    b.acp_agent.is_none()
                }
        })
    }

    /// Returns `true` if the direct-API provider has a configured key source.
    #[must_use]
    pub fn native_provider_configured(&self, provider: LlmProviderKind) -> bool {
        if self
            .settings
            .provider_keys
            .iter()
            .any(|k| k.provider == provider && k.source != ApiKeySource::None)
        {
            return true;
        }
        self.setup.native_health(provider).is_some_and(|e| {
            matches!(
                e.status,
                ProviderHealthStatus::Ready | ProviderHealthStatus::RateLimited { .. }
            )
        })
    }

    /// Returns `true` if the selected onboarding model is compatible with `provider`.
    #[must_use]
    pub fn setup_model_matches_provider(&self, provider: LlmProviderKind) -> bool {
        let Some(model) = self
            .setup
            .selected_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return true;
        };
        let parsed = model_provider_for_id(model);
        parsed == provider
    }

    /// Returns `true` when the primary Continue / Finish button in onboarding should be enabled.
    #[must_use]
    pub fn setup_continue_enabled(&self) -> bool {
        if !self.setup.open {
            return false;
        }
        match self.setup.step {
            SetupStep::Welcome => true,
            SetupStep::Agent => {
                if self.settings.saving_api_key || self.setup.awaiting_default_save {
                    return false;
                }
                match self.setup.agent_mode {
                    SetupAgentMode::Cli => {
                        self.cli_backend_launchable(
                            self.setup.selected_backend,
                            self.setup.selected_acp_agent.as_deref(),
                        ) && !self.cli_signed_out(self.setup.selected_backend)
                    }
                    SetupAgentMode::ApiKey => {
                        self.native_provider_configured(self.setup.selected_provider)
                            && self.setup_model_matches_provider(self.setup.selected_provider)
                    }
                }
            }
            SetupStep::Project => {
                if self.new_project_modal.folder.trim().is_empty() {
                    return false;
                }
                if self.new_project_modal.mode == NewProjectMode::CreateNew
                    && self.new_project_modal.name.trim().is_empty()
                {
                    return false;
                }
                true
            }
            SetupStep::Pending | SetupStep::Done => false,
        }
    }

    /// Opens the onboarding dialog from Settings without touching the active session or draft.
    pub fn open_setup_from_settings(&mut self) {
        self.setup.open = true;
        self.setup.step = SetupStep::Welcome;
        self.setup.resolving = false;
        self.setup.manual_reopen = true;
        self.setup.return_to_settings = self.settings.open;
        self.setup.return_focus = self.input_focus;
        self.setup.api_key_error = None;
        self.setup.default_save_error = None;
        self.setup.status_save_error = None;
        self.setup.session_create_error = None;
        self.setup.session_confirmed = false;
        self.setup.pending_advance_to_project = false;
        self.setup.focus = SetupFocus::Primary;
        // Never keep an unsubmitted secret across open/close transitions.
        self.settings.cancel_api_key_entry();
        if self.has_workspace() && self.new_project_modal.folder.trim().is_empty() {
            self.new_project_modal.open_for(&self.workspace_root);
            self.new_project_modal.open = false;
        }
    }

    /// Clears any unsubmitted API key draft held while onboarding is active.
    pub fn clear_setup_secret_draft(&mut self) {
        if self.settings.api_key_entry.is_some() {
            self.settings.cancel_api_key_entry();
        }
    }

    /// Switches the onboarding step and clears unsubmitted secret drafts.
    pub fn set_setup_step(&mut self, step: SetupStep) {
        if step != SetupStep::Agent {
            self.clear_setup_secret_draft();
            self.setup.api_key_error = None;
        }
        self.setup.step = step;
        self.setup.focus = SetupFocus::Primary;
    }

    /// Closes onboarding without modifying persisted `setup_status` (used when
    /// closing a manual reopen from Settings).
    pub fn close_setup_preserving_session(&mut self) {
        self.clear_setup_secret_draft();
        self.setup.open = false;
        self.setup.step = SetupStep::Done;
        self.setup.manual_reopen = false;
        self.setup.awaiting_default_save = false;
        self.setup.pending_advance_to_project = false;
        self.setup.api_key_error = None;
        self.setup.default_save_error = None;
        self.setup.session_create_error = None;
        if self.setup.return_to_settings {
            self.settings.open = true;
            self.setup.return_to_settings = false;
        } else {
            self.input_focus = self.setup.return_focus;
        }
    }

    /// Builds a version-checked `UpdateSettings` command to save `[desktop] setup_status`.
    pub fn build_save_setup_status_command(
        &mut self,
        status: SetupStatus,
    ) -> Option<ClientCommand> {
        if !self.settings.config_loaded || self.settings.config_problem.is_some() {
            return None;
        }
        let updated = match set_setup_status_toml(self.settings.config_toml.expose(), status) {
            Ok(toml) => toml,
            Err(err) => {
                self.setup.status_save_error = Some(err);
                return None;
            }
        };
        self.setup.awaiting_status_save = Some(status);
        self.setup.status_save_error = None;
        Some(ClientCommand::UpdateSettings {
            raw_toml: zeal_protocol::SecretText::new(updated),
            expected_sha256: Some(self.settings.config_sha256.clone()),
        })
    }

    /// Builds a version-checked `UpdateSettings` command for the selected default backend/model.
    pub fn build_save_setup_default_command(&mut self) -> Option<ClientCommand> {
        if !self.settings.config_loaded || self.settings.config_problem.is_some() {
            self.setup.default_save_error = Some(
                "config.toml has syntax errors; fix it in Settings before saving defaults."
                    .to_string(),
            );
            return None;
        }
        let (backend, model, acp_agent) = match self.setup.agent_mode {
            SetupAgentMode::Cli => (
                self.setup.selected_backend,
                self.setup.selected_model.as_deref(),
                if self.setup.selected_backend == BackendKind::Acp {
                    self.setup.selected_acp_agent.as_deref()
                } else {
                    None
                },
            ),
            SetupAgentMode::ApiKey => {
                let model = self
                    .setup
                    .selected_model
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(match self.setup.selected_provider {
                        LlmProviderKind::Anthropic => "anthropic/claude-sonnet-4-6",
                        LlmProviderKind::OpenAi => "openai/gpt-4o",
                        LlmProviderKind::Gemini => "gemini/gemini-2.5-pro",
                    });
                (BackendKind::Native, Some(model), None)
            }
        };
        let updated = match set_default_backend_toml(
            self.settings.config_toml.expose(),
            backend,
            model,
            acp_agent,
        )
        // Choosing a provider as the default also turns it on.
        .and_then(|toml| {
            match ProviderId::for_route(backend, model, acp_agent, &self.settings.parsed_config) {
                Some(id) => set_provider_enabled_toml(&toml, &id, true),
                None => Ok(toml),
            }
        }) {
            Ok(toml) => toml,
            Err(err) => {
                self.setup.default_save_error = Some(err);
                return None;
            }
        };
        self.setup.awaiting_default_save = true;
        self.setup.default_save_error = None;
        Some(ClientCommand::UpdateSettings {
            raw_toml: zeal_protocol::SecretText::new(updated),
            expected_sha256: Some(self.settings.config_sha256.clone()),
        })
    }

    /// Evaluates the launch-time onboarding entry decision once settings have arrived.
    pub fn resolve_setup_on_settings(&mut self) -> Option<ClientCommand> {
        if self.setup.resolved_once {
            return None;
        }
        self.setup.resolved_once = true;
        self.setup.resolving = false;

        if self.setup.skip_requested_while_resolving {
            self.setup.skip_requested_while_resolving = false;
            self.setup.open = false;
            self.setup.step = SetupStep::Done;
            return self.build_save_setup_status_command(SetupStatus::Dismissed);
        }

        let has_safe_launch_folder = self.setup.launch_folder.as_deref().is_some_and(|ws| {
            zeal_core::check_default_workspace(std::path::Path::new(ws), self.state_dir.as_deref())
                .is_ok()
        });
        let inputs = SetupInputs {
            explicit_session_attach: self.setup.explicit_session_attach,
            setup_status: self.setup.status,
            has_prior_sessions: self.setup.has_prior_sessions,
            explicit_usable_agent: self.has_explicit_usable_agent(),
            has_safe_launch_folder,
            manual_reopen: self.setup.manual_reopen,
        };
        match setup_entry(&inputs) {
            Some(step) => {
                self.setup.open = true;
                self.setup.step = step;
                self.setup.focus = SetupFocus::Primary;
                self.awaiting_initial_workspace = false;
                if has_safe_launch_folder && let Some(folder) = self.setup.launch_folder.clone() {
                    self.new_project_modal.mode = NewProjectMode::OpenExisting;
                    self.new_project_modal.folder = folder;
                    self.new_project_modal.error = None;
                }
            }
            None => {
                self.setup.open = false;
                self.setup.step = SetupStep::Done;
                if self.setup.pending_launch_workspace.is_some()
                    && !self.setup.explicit_session_attach
                {
                    self.setup.deferred_launch_ready = true;
                }
            }
        }
        None
    }

    /// Fills the onboarding starter prompt only if the composer draft is empty.
    /// Never sends the prompt automatically.
    pub fn apply_starter_prompt_suggestion(&mut self) -> bool {
        if self.composer_text.trim().is_empty() {
            self.composer_text = ONBOARDING_STARTER_PROMPT.to_string();
            self.composer_selection = None;
            self.setup.show_starter_suggestion = false;
            self.input_focus = InputFocus::Composer;
            true
        } else {
            false
        }
    }

    fn sync_setup_acks(&mut self, problem: Option<&str>) {
        if problem.is_some() {
            return;
        }
        if self.setup.awaiting_default_save {
            self.setup.awaiting_default_save = false;
            self.setup.default_saved = true;
            self.setup.default_save_error = None;
            if self.setup.pending_advance_to_project {
                self.setup.pending_advance_to_project = false;
                if self.setup.open && self.setup.step == SetupStep::Agent {
                    self.set_setup_step(SetupStep::Project);
                }
            }
        }
        if let Some(expected) = self.setup.awaiting_status_save
            && self.setup.status == Some(expected)
        {
            self.setup.awaiting_status_save = None;
            self.setup.status_save_error = None;
            match expected {
                SetupStatus::Complete => {
                    self.setup.open = false;
                    self.setup.step = SetupStep::Done;
                    self.setup.manual_reopen = false;
                    self.setup.show_starter_suggestion = true;
                    if self.setup.return_to_settings {
                        self.settings.open = true;
                        self.setup.return_to_settings = false;
                    } else {
                        self.input_focus = InputFocus::Composer;
                    }
                }
                SetupStatus::Dismissed => {
                    self.clear_setup_secret_draft();
                    self.setup.open = false;
                    self.setup.step = SetupStep::Done;
                    self.setup.manual_reopen = false;
                    if self.setup.return_to_settings {
                        self.settings.open = true;
                        self.setup.return_to_settings = false;
                    } else {
                        self.input_focus = InputFocus::Composer;
                    }
                }
            }
        }
    }

    /// Standard has no movement keys, so there the composer keeps the keys.
    fn can_focus_conversation(&self) -> bool {
        self.shortcuts.preset() != Preset::Standard && !self.is_launchpad()
    }

    /// Takes the keys away from the composer, so that the movement keys scroll the
    /// conversation. A rename that is open stays.
    pub fn focus_conversation(&mut self) {
        if self.can_focus_conversation() && self.left_pane.renaming_session_id.is_none() {
            self.focus_composer();
            self.input_focus = InputFocus::Conversation;
        }
    }

    /// What a key moves. `None` wherever text can be typed or a question is open.
    #[must_use]
    pub fn movement(&self, key: &str, ctrl: bool, alt: bool, shift: bool) -> Option<Movement> {
        let can_move = match self.key_target() {
            KeyTarget::Conversation => true,
            KeyTarget::Settings => {
                self.settings.focus == SettingsFocus::None && !self.settings.raw_editor_open
            }
            _ => false,
        };
        if !can_move {
            return None;
        }
        movement_for(self.shortcuts.preset(), key, ctrl, alt, shift)
    }

    /// The command of "Check now". `None` while a check runs or without a connection.
    #[must_use]
    pub fn check_for_update(&mut self) -> Option<ClientCommand> {
        if self.update_check_pending || self.disconnected.is_some() {
            return None;
        }
        self.update_check_pending = true;
        Some(ClientCommand::CheckForUpdate)
    }

    /// The one line that says where updates stand.
    #[must_use]
    pub fn update_title(&self) -> &'static str {
        if self.update_check_pending {
            return "Checking…";
        }
        match self.update_state {
            None => "No check result yet",
            Some(UpdateState::Current) => "No newer stable release",
            // The message below names the version and how to install it.
            Some(UpdateState::Available) => "Update available",
            Some(UpdateState::NoRelease) => "No release published yet",
            Some(UpdateState::Offline) => "Release server unavailable",
            Some(UpdateState::Unsupported) => "Updates not supported",
            Some(UpdateState::Failed) => "Update check failed",
        }
    }

    pub fn dismiss_update(&mut self) {
        self.update = None;
    }

    fn apply_update_status(&mut self, latest: Option<String>, message: String, state: UpdateState) {
        self.update_check_pending = false;
        self.update_state = Some(state);
        self.update_latest.clone_from(&latest);
        self.update_result = Some(message.clone());
        if latest.is_some() && self.announced_update != latest {
            self.announced_update.clone_from(&latest);
            self.update = Some(UpdateNotice { latest, message });
        }
    }

    fn reset_turn_progress(&mut self) {
        if let Some(active) = self.active_session_id.as_deref() {
            self.pending_cancels.remove(active);
        }
        self.recovery_sent = false;
        self.last_turn_error = None;
        self.queued_messages.clear();
    }

    /// Whether the active session has a pending Stop request awaiting an authoritative ending.
    #[must_use]
    pub fn is_cancelling(&self) -> bool {
        self.active_session_id
            .as_deref()
            .is_some_and(|sid| self.pending_cancels.contains(sid))
    }

    /// Whether `session_id` has a pending Stop request awaiting an authoritative ending.
    #[must_use]
    pub fn is_session_cancelling(&self, session_id: &str) -> bool {
        self.pending_cancels.contains(session_id)
    }

    /// Clears a pending Stop request for `session_id` (e.g. if sending `CancelTurn` failed).
    pub fn clear_pending_cancel(&mut self, session_id: &str) {
        self.pending_cancels.remove(session_id);
    }

    /// Whether the active turn is running and has not emitted any thinking, text, or tool output yet.
    #[must_use]
    pub fn waiting_for_first_event(&self) -> bool {
        if !self.streaming || self.is_cancelling() || !self.pending_approvals.is_empty() {
            return false;
        }
        !self
            .blocks
            .iter()
            .rev()
            .take_while(|block| !matches!(block, ChatBlock::User(_)))
            .any(|block| {
                matches!(
                    block,
                    ChatBlock::Assistant { .. }
                        | ChatBlock::ToolGroup(_)
                        | ChatBlock::SubagentCard { .. }
                )
            })
    }

    /// Records a prompt that was just sent, so that it is not lost if it does not arrive.
    pub fn track_submission(&mut self, session_id: String, content: String, raw_input: String) {
        // A queued message would be credited with the reply that is still arriving.
        self.turn_timing = (!self.streaming).then(|| ClientTurnTiming {
            sent: Instant::now(),
            turn_seq: None,
            first_text: None,
            painted: None,
            completed: None,
        });
        self.pending_submission = Some(PendingSubmission {
            session_id,
            content,
            raw_input,
            attached_files: self.attached_files.clone(),
            baseline_seq: self.last_seq,
            restored: false,
        });
    }

    /// The timing of the sent prompt while it is shown live, once the chat confirmed it.
    fn live_timing(&mut self) -> Option<&mut ClientTurnTiming> {
        if self.replaying {
            return None;
        }
        self.turn_timing.as_mut().filter(|t| t.turn_seq.is_some())
    }

    fn mark_turn_completed(&mut self) {
        if let Some(timing) = self.live_timing() {
            timing.completed.get_or_insert_with(Instant::now);
        }
    }

    /// Records that received reply text is on screen. Returns `false` if nothing waited.
    pub fn mark_turn_painted(&mut self) -> bool {
        let Some(timing) = self
            .turn_timing
            .as_mut()
            .filter(|t| t.first_text.is_some() && t.painted.is_none())
        else {
            return false;
        };
        timing.painted = Some(Instant::now());
        true
    }

    /// The finished record, once: the turn is complete and its text, if any, was painted.
    pub fn take_turn_timing(&mut self) -> Option<ClientTurnTiming> {
        self.turn_timing
            .take_if(|t| t.completed.is_some() && (t.first_text.is_none() || t.painted.is_some()))
    }

    /// Puts a prompt that may not have arrived back into the composer, before any text that
    /// was typed since.
    fn restore_submission(&mut self) {
        let Some(pending) = self.pending_submission.as_mut().filter(|p| !p.restored) else {
            return;
        };
        if self.active_session_id.as_deref() != Some(pending.session_id.as_str()) {
            return;
        }
        pending.restored = true;
        if self.composer_text.trim().is_empty() {
            self.composer_text.clone_from(&pending.raw_input);
        } else if !pending.raw_input.is_empty() {
            self.composer_text = format!("{}\n\n{}", pending.raw_input, self.composer_text);
        }
        self.composer_selection = None;
        for file in &pending.attached_files {
            if !self.attached_files.contains(file) {
                self.attached_files.push(file.clone());
            }
        }
    }

    /// The session shows a prompt. If it is the one that was sent, it needs no copy.
    fn confirm_submission(&mut self, seq: u64, content: &str) {
        let Some(pending) = self.pending_submission.take_if(|pending| {
            seq > pending.baseline_seq
                && pending.content == content
                && self.active_session_id.as_deref() == Some(pending.session_id.as_str())
        }) else {
            return;
        };
        if let Some(timing) = &mut self.turn_timing {
            timing.turn_seq = Some(seq);
        }
        if pending.restored
            && self.composer_text == pending.raw_input
            && self.attached_files == pending.attached_files
        {
            self.composer_text.clear();
            self.composer_selection = None;
            self.attached_files.clear();
        }
    }

    /// Remembers the backend settings, to show them again if the daemon refuses a change.
    pub fn snapshot_backend(&mut self) {
        self.pin_side_targets();
        self.backend_before_change = Some(BackendSnapshot {
            backend: self.active_backend,
            model: self.model.clone(),
            acp_agent: self.acp_agent.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            account: self.account.clone(),
        });
    }

    /// The sign-in state of the CLI account the chat would use on `backend`.
    #[must_use]
    pub fn cli_sign_in(&self, backend: BackendKind) -> Option<CliSignIn> {
        let entry = self.setup.cli_health(backend, None)?;
        match self.account.as_deref() {
            Some(dir) if backend == self.active_backend => entry
                .named_accounts
                .iter()
                .find(|account| account.dir == dir)
                .and_then(|account| account.sign_in),
            _ => entry.sign_in,
        }
    }

    /// Whether the chat is bound to a folder that is no longer set up.
    #[must_use]
    pub fn account_missing(&self) -> bool {
        self.settings.config_loaded
            && self.account.as_deref().is_some_and(|dir| {
                !self
                    .settings
                    .parsed_config
                    .accounts
                    .contains_dir(self.active_backend, dir)
            })
    }

    /// The accounts the composer offers for this chat: the folder (`None` is the
    /// default), the name as drawn, and whether it is the chat's own. Empty when
    /// there is nothing to choose.
    #[must_use]
    pub fn account_choices(&self) -> Vec<(Option<String>, String, bool)> {
        let backend = self.active_backend;
        let Some(named) = self.settings.parsed_config.accounts.for_backend(backend) else {
            return Vec::new();
        };
        if self.active_session_id.is_none() || (named.is_empty() && self.account.is_none()) {
            return Vec::new();
        }
        std::iter::once((None, "Default".to_string()))
            .chain(named.iter().map(|(name, dir)| {
                (
                    Some(dir.to_string_lossy().into_owned()),
                    self.shown_name(name),
                )
            }))
            .map(|(dir, name)| {
                let current = dir == self.account;
                (dir, name, current)
            })
            .collect()
    }

    /// Moves the chat to another account of its CLI. Only this command changes
    /// the account of a chat.
    pub fn switch_account_command(&mut self, account: Option<String>) -> Option<ClientCommand> {
        if self.streaming || account == self.account {
            return None;
        }
        let session_id = self.active_session_id.clone()?;
        self.snapshot_backend();
        Some(ClientCommand::SwitchBackend {
            session_id,
            target_backend: self.active_backend,
            target_model: self.model.clone(),
            target_acp_agent: None,
            target_reasoning_effort: self.reasoning_effort.clone(),
            reason: Some("Switched account".to_string()),
            target_account: account,
        })
    }

    /// Takes the chat's account and shows its model lists. Call after `active_backend`.
    pub fn set_account(&mut self, account: Option<String>) {
        if self.account != account {
            self.account = account;
            self.sync_provider_models();
        }
    }

    fn sync_provider_models(&mut self) {
        self.provider_models = self
            .all_provider_models
            .iter()
            .filter(|p| {
                let own = (p.backend == self.active_backend).then_some(self.account.as_ref());
                p.account.as_ref() == own.flatten()
            })
            .cloned()
            .collect();
    }

    /// The model lists of the default accounts, for Settings.
    #[must_use]
    pub fn default_provider_models(&self) -> Vec<zeal_protocol::ProviderModels> {
        if self.account.is_none() {
            return self.provider_models.clone();
        }
        self.all_provider_models
            .iter()
            .filter(|p| p.account.is_none())
            .cloned()
            .collect()
    }

    /// The chat's account as it may be drawn: its name, or its folder if it is no longer
    /// set up. `None` for the default account.
    #[must_use]
    pub fn account_label(&self) -> Option<String> {
        let dir = self.account.as_deref()?;
        let name = self
            .settings
            .parsed_config
            .accounts
            .name_for_dir(self.active_backend, dir);
        Some(self.shown_name(name.unwrap_or(dir)))
    }

    /// The command that stops the running turn and what waits behind it.
    pub fn stop_turn(&mut self) -> Option<ClientCommand> {
        if !self.streaming || self.is_cancelling() || self.disconnected.is_some() {
            return None;
        }
        let session_id = self.active_session_id.clone()?;
        self.pending_cancels.insert(session_id.clone());
        Some(ClientCommand::CancelTurn { session_id })
    }

    /// The failure at the end of the conversation, while the user can act on it.
    #[must_use]
    pub fn actionable_recovery(&self) -> Option<&RecoveryBlock> {
        if self.streaming || self.replaying || self.recovery_sent || self.disconnected.is_some() {
            return None;
        }
        self.blocks
            .iter()
            .rev()
            .find(|block| {
                !matches!(
                    block,
                    ChatBlock::HandoffDivider { .. } | ChatBlock::SystemNotice(_)
                )
            })
            .and_then(|block| match block {
                ChatBlock::Recovery(recovery) => Some(recovery.as_ref()),
                _ => None,
            })
    }

    /// Retries the failed turn, or asks first if that can repeat what its tools did.
    pub fn retry_turn(&mut self) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        let recovery = self.actionable_recovery()?;
        let turn_seq = recovery.turn_seq;
        if recovery.had_side_effects {
            let confirmation = PendingConfirmation::RetryTurnWithSideEffects {
                session_id,
                turn_seq,
                affected_tools: recovery.affected_tools.clone(),
                ambiguous_tools: recovery.ambiguous_tools,
            };
            self.request_confirmation(confirmation);
            return None;
        }
        self.recovery_sent = true;
        Some(ClientCommand::RetryTurn {
            session_id,
            turn_seq,
        })
    }

    /// Asks the agent to go on from where the failed turn ended.
    pub fn continue_turn(&mut self) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        let recovery = self.actionable_recovery()?;
        let content = continue_prompt(recovery.ambiguous_tools, &recovery.affected_tools);
        self.pending_confirmation = None;
        self.recovery_sent = true;
        Some(ClientCommand::SendPrompt {
            session_id,
            content,
        })
    }

    pub fn toggle_recovery_details(&mut self, block_index: usize) {
        if let Some(ChatBlock::Recovery(block)) = self.blocks.get_mut(block_index) {
            block.details_expanded = !block.details_expanded;
        }
    }

    /// Forgets what only the old connection knew. The conversation comes again.
    pub fn connection_restored(&mut self) {
        self.disconnected = None;
        self.reconnecting = false;
        self.can_reconnect = true;
        self.daemon_stopping = None;
        // Queries sent on the old connection will never be answered.
        self.pending_mention_queries.clear();
        self.replaying = self.active_session_id.is_some();
        self.status_message = Some("Reconnected to the Zeal daemon".to_string());
    }

    /// Records the end of the connection. No result arrives for anything that was sent.
    pub fn disconnect(&mut self, reason: String) {
        self.disconnected = Some(match self.daemon_stopping.take() {
            Some(stopping) => format!("The Zeal daemon stopped: {stopping}"),
            None => reason,
        });
        self.reconnecting = false;
        self.turn_timing = None;
        self.pending_cancels.clear();
        self.reset_turn_progress();
        self.restore_submission();
        self.pending_approvals.clear();
        self.working_session_started_at.clear();
        self.permission_review_open = false;
        self.streaming = false;
        self.turn_started_at = None;
        self.thinking_started_at = None;
        self.latest_verification = None;
        self.pending_confirmation = None;
        self.in_flight = None;
        // A login ends with its connection, so none of its state applies.
        self.provider_login = ProviderLoginState::default();
        if std::mem::take(&mut self.worktree_pending)
            && let Some(pending) = self.pending_worktree_prompt.take()
        {
            self.restore_pending_worktree_prompt(
                pending,
                "Disconnected while creating worktree; prompt was not sent to the local checkout."
                    .to_string(),
            );
        } else {
            self.pending_worktree_prompt = None;
        }
        self.mention_query_in_flight = None;
        self.mention_query_session_id = None;
        self.pending_mention_queries.clear();
        self.update_check_pending = false;
        self.clear_branch_picker_cache();
        self.invalidate_changes();
        self.invalidate_pulls_generation();
        self.clear_active_review_for_disconnect();
        if self.setup.open {
            self.setup.awaiting_default_save = false;
            self.setup.pending_advance_to_project = false;
            self.setup.awaiting_status_save = None;
            if self.setup.step == SetupStep::Pending && !self.setup.session_confirmed {
                self.setup.session_create_error=Some("Connection lost. Check your recent sessions before opening this project again.".into());
                self.setup.active_request_id = None;
                self.setup.pending_project_root = None;
                self.setup.step = SetupStep::Project;
                self.awaiting_session_create = false;
            }
        }
        self.settings.apply_disconnect();
        self.connections.apply_disconnect();
    }

    fn invalidate_pulls_generation(&mut self) {
        self.pulls_generation = self.pulls_generation.wrapping_add(1);
        self.pulls_expected = None;
    }

    fn invalidate_pulls(&mut self) {
        self.invalidate_pulls_generation();
        self.pulls.clear();
        self.pull_suggestions.clear();
        self.pull_discovery_enabled = false;
        self.pull_origin = None;
        self.pull_branch = None;
        self.pull_discovery_outcome = None;
        self.link_pr_open = false;
        self.link_pr_input.clear();
        self.link_pr_preview = None;
        self.link_pr_error = None;
    }

    /// Requests durable pull request links and optional GitHub metadata/suggestions,
    /// advancing an independent generation so stale replies from earlier chats are dropped.
    pub fn request_pulls(&mut self, refresh: bool) -> ClientCommand {
        let session_id = self.active_session_id.clone().unwrap_or_default();
        self.pulls_generation = self.pulls_generation.wrapping_add(1);
        let generation = self.pulls_generation;
        self.pulls_expected = Some((session_id.clone(), generation));
        ClientCommand::GetSessionPulls {
            session_id,
            generation,
            refresh,
        }
    }

    /// Whether the Link PR form is on screen. It lives in the Review tab.
    #[must_use]
    pub fn link_pr_visible(&self) -> bool {
        self.link_pr_open
            && self.pull_review.is_none()
            && self.right_pane_open
            && self.right_pane.is_showing_tab(RightPaneTab::Diffs)
    }

    /// The linked pull request Review names in its header: the one whose head is `branch`,
    /// else the newest link.
    #[must_use]
    pub fn review_pull_badge(&self, branch: Option<&str>) -> Option<ReviewPullBadge> {
        let record = self
            .pulls
            .iter()
            .find(|r| {
                r.metadata
                    .as_ref()
                    .is_some_and(|m| Some(m.head_branch.as_str()) == branch)
            })
            .or_else(|| self.pulls.last())?;
        let meta = record.metadata.as_ref();
        // Never show a passing state when CI is unknown.
        let checks = meta.map_or(PullChecksState::Unavailable, |m| m.checks);
        // Old checks say nothing about the head, and the header has little room.
        let checks_label = match checks {
            _ if meta.is_some_and(|m| m.stale) => "Stale",
            PullChecksState::Passed => "CI passed",
            PullChecksState::Failed => "CI failed",
            PullChecksState::Pending => "CI pending",
            PullChecksState::Unavailable => "Checks unavailable",
        };
        Some(ReviewPullBadge {
            key: record.link.key.clone(),
            checks,
            label: format!("#{} · {checks_label}", record.link.key.number),
        })
    }

    /// Opens the Link PR form in Review and routes keyboard input to it.
    pub fn open_link_pr(&mut self) {
        // Leaving a PR view can stop on an unsaved draft, which asks first.
        while self.pull_review.is_some() {
            if !self.close_pull_review() {
                return;
            }
        }
        if !self.right_pane_open || !self.right_pane.is_showing_tab(RightPaneTab::Diffs) {
            self.right_pane_open = true;
            self.saved_panes_before_focus = None;
            self.right_pane.open_tab(RightPaneTab::Diffs);
        }
        self.link_pr_open = true;
        self.link_pr_input.clear();
        self.link_pr_preview = None;
        self.link_pr_error = None;
        self.input_focus = InputFocus::LinkPrInput;
    }

    /// Dismisses the Link PR form and returns keyboard focus to the composer.
    pub fn close_link_pr(&mut self) {
        self.link_pr_open = false;
        self.link_pr_input.clear();
        self.link_pr_preview = None;
        self.link_pr_error = None;
        if self.input_focus == InputFocus::LinkPrInput {
            self.input_focus = InputFocus::Composer;
        }
    }

    /// Updates the Link PR input and refreshes the live canonical preview/error.
    pub fn set_link_pr_input(&mut self, value: String) {
        self.link_pr_input = value;
        self.refresh_link_pr_preview();
    }

    pub fn refresh_link_pr_preview(&mut self) {
        if self.link_pr_input.trim().is_empty() {
            self.link_pr_preview = None;
            self.link_pr_error = None;
            return;
        }
        let origin = self
            .pull_origin
            .as_ref()
            .map(|(o, r)| (o.as_str(), r.as_str()));
        match zeal_protocol::parse_pull_reference(&self.link_pr_input, origin) {
            Ok(key) => {
                self.link_pr_preview = Some(key);
                self.link_pr_error = None;
            }
            Err(msg) => {
                self.link_pr_preview = None;
                self.link_pr_error = Some(msg.to_string());
            }
        }
    }

    /// Confirms the previewed PR reference and returns the `SetSessionPull` command.
    pub fn confirm_link_pr(&mut self) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        let key = self.link_pr_preview.clone()?;
        self.close_link_pr();
        Some(ClientCommand::SetSessionPull {
            session_id,
            key,
            linked: true,
            source: Some(zeal_protocol::PullSource::Manual),
        })
    }

    /// Returns a command to remove a durable PR association (never mutates GitHub).
    #[must_use]
    pub fn unlink_pull(&self, key: zeal_protocol::PullKey) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        Some(ClientCommand::SetSessionPull {
            session_id,
            key,
            linked: false,
            source: None,
        })
    }

    /// Returns a command to confirm a branch-discovered PR suggestion.
    #[must_use]
    pub fn confirm_pull_suggestion(&self, key: zeal_protocol::PullKey) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        Some(ClientCommand::SetSessionPull {
            session_id,
            key,
            linked: true,
            source: Some(zeal_protocol::PullSource::BranchConfirmed),
        })
    }

    /// Returns a command toggling per-session opt-in branch discovery consent.
    #[must_use]
    pub fn set_pull_discovery_command(&self, enabled: bool) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        Some(ClientCommand::SetPullDiscovery {
            session_id,
            enabled,
        })
    }

    /// Returns the currently open GitHub PR Review view state, if any.
    #[must_use]
    pub fn active_review(&self) -> Option<&PullReviewState> {
        self.pull_review.as_ref()
    }

    fn next_review_request_id(&mut self) -> u64 {
        self.review_request_id = self.review_request_id.wrapping_add(1);
        self.review_request_id
    }

    fn next_review_generation(&mut self) -> u64 {
        self.review_generation = self.review_generation.wrapping_add(1);
        self.review_generation
    }

    fn capture_review_return(&self) -> PullReviewReturnSnapshot {
        PullReviewReturnSnapshot {
            right_pane_open: self.right_pane_open,
            saved_panes_before_focus: self.saved_panes_before_focus,
            right_pane: self.right_pane.capture_view_snapshot(),
            input_focus: self.input_focus,
        }
    }

    /// Selects the preferred configured GitHub account for reading PR review details.
    /// Returns `(account_id, label, disconnected)`.
    fn select_github_account_for_review(&self) -> Option<(String, String, bool)> {
        if let Some(acc) = self
            .settings
            .github_accounts
            .iter()
            .find(|a| !a.disconnected && a.read_configured)
        {
            return Some((acc.account_id.clone(), acc.label.clone(), false));
        }
        self.settings
            .github_accounts
            .first()
            .map(|a| (a.account_id.clone(), a.label.clone(), true))
    }

    fn build_review_details_command(
        &mut self,
        target: zeal_protocol::ReviewTarget,
        generation: u64,
        section: zeal_protocol::ReviewSection,
        page: u32,
    ) -> ClientCommand {
        let request_id = self.next_review_request_id();
        ClientCommand::GetPullReviewDetails {
            request_id,
            generation,
            target,
            section,
            page: page.max(1),
            per_page: zeal_protocol::MAX_REVIEW_PAGE_SIZE,
        }
    }

    /// Opens the GitHub PR Review view for `key` inside the existing Right Pane,
    /// preserving prior tab/split/diff/focus state for Back/Escape return.
    pub fn open_pull_review(&mut self, key: zeal_protocol::PullKey) -> Vec<ClientCommand> {
        let Some(session_id) = self.active_session_id.clone() else {
            return Vec::new();
        };
        let Some(pull) = key.validated() else {
            return Vec::new();
        };
        if let Some(review) = self.pull_review.as_mut()
            && review.draft_mode
            && review.draft_dirty
        {
            // Never discard an edited draft silently.
            review.draft.discard_confirm = true;
            review.draft.pending_discard_action = Some(PendingDraftDiscard::OpenPull(pull));
            return Vec::new();
        }
        let prior_return = self
            .pull_review
            .as_ref()
            .map(|r| r.prior_return.clone())
            .unwrap_or_else(|| self.capture_review_return());
        let selected_account = self.select_github_account_for_review();
        let generation = self.next_review_generation();

        let (account_id, account_label, disconnected) = match selected_account {
            Some((id, label, disc)) => (Some(id), Some(label), disc),
            None => (None, None, false),
        };
        let target = account_id
            .clone()
            .map(|acc_id| zeal_protocol::ReviewTarget {
                session_id: session_id.clone(),
                account_id: acc_id,
                pull: pull.clone(),
            });
        let can_fetch = target.is_some() && !disconnected;
        let checks = ReviewChecksPageState {
            loading: can_fetch,
            page_number: 1,
            safe_url: Some(pull.canonical_url()),
            ..ReviewChecksPageState::default()
        };
        let discussion = ReviewDiscussionPageState {
            page_number: 1,
            safe_url: Some(pull.canonical_url()),
            ..ReviewDiscussionPageState::default()
        };
        self.pull_review = Some(PullReviewState {
            session_id,
            account_id,
            account_label,
            target: target.clone(),
            request_generation: generation,
            active_section: zeal_protocol::ReviewSection::Checks,
            checks,
            discussion,
            resolved_head_sha: None,
            expanded_check_ids: std::collections::BTreeSet::new(),
            job_logs: std::collections::BTreeMap::new(),
            selected_feedback: Vec::new(),
            feedback: ReviewFeedbackPanelState::default(),
            mutation: PullMutationPanelState::default(),
            disconnected,
            unlinked: false,
            draft_mode: false,
            draft_dirty: false,
            draft_origin: None,
            draft_branch: None,
            draft: PullDraftState::default(),
            return_to_review: None,
            prior_return,
        });
        self.right_pane_open = true;
        self.saved_panes_before_focus = None;
        self.input_focus = InputFocus::PullReview;

        if let Some(target) = target
            && !disconnected
        {
            vec![self.build_review_details_command(
                target,
                generation,
                zeal_protocol::ReviewSection::Checks,
                1,
            )]
        } else if self.settings.github_accounts.is_empty() {
            vec![ClientCommand::GetGitHubAccounts]
        } else {
            Vec::new()
        }
    }

    /// Opens the Review view in Prepare PR draft mode (works before a PR exists).
    pub fn open_prepare_pr(&mut self) -> Vec<ClientCommand> {
        let Some(session_id) = self.active_session_id.clone() else {
            return Vec::new();
        };
        if let Some(review) = self.pull_review.as_mut()
            && review.draft_mode
            && review.draft_dirty
        {
            review.draft.discard_confirm = true;
            review.draft.pending_discard_action = Some(PendingDraftDiscard::OpenPreparePr);
            return Vec::new();
        }
        let prior_return = self
            .pull_review
            .as_ref()
            .map(|r| r.prior_return.clone())
            .unwrap_or_else(|| self.capture_review_return());
        let selected_account = self.select_github_account_for_review();
        let (account_id, account_label, disconnected) = match selected_account {
            Some((id, label, disc)) => (Some(id), Some(label), disc),
            None => (None, None, false),
        };
        let generation = self.next_review_generation();
        let request_id = self.next_review_request_id();
        let origin = self.pull_origin.clone();
        // Only for display while loading: core reads the head from the checkout itself.
        let branch = self.right_pane.active_diffs().visible_branch();
        let branch = branch.map(str::to_string);
        self.pull_review = Some(PullReviewState {
            session_id: session_id.clone(),
            account_id,
            account_label,
            target: None,
            request_generation: generation,
            active_section: zeal_protocol::ReviewSection::Checks,
            checks: ReviewChecksPageState::default(),
            discussion: ReviewDiscussionPageState::default(),
            resolved_head_sha: None,
            expanded_check_ids: std::collections::BTreeSet::new(),
            job_logs: std::collections::BTreeMap::new(),
            selected_feedback: Vec::new(),
            feedback: ReviewFeedbackPanelState::default(),
            mutation: PullMutationPanelState::default(),
            disconnected,
            unlinked: false,
            draft_mode: true,
            draft_dirty: false,
            draft_origin: origin.clone(),
            draft_branch: branch.clone(),
            draft: PullDraftState {
                loading: true,
                pending_request_id: Some(request_id),
                head_branch: branch.clone().unwrap_or_default(),
                ..PullDraftState::default()
            },
            return_to_review: None,
            prior_return,
        });
        self.right_pane_open = true;
        self.saved_panes_before_focus = None;
        self.input_focus = InputFocus::PullReview;
        vec![ClientCommand::BuildPullDraft {
            request_id,
            session_id,
            target_repo: None,
            base_branch: None,
            head_owner: None,
            head_repo: None,
            head_branch: None,
            existing_pull: None,
        }]
    }

    /// Opens the PR draft view in Edit/Update mode for the currently reviewed PR.
    pub fn open_edit_pull_draft(&mut self) -> Option<ClientCommand> {
        let (session_id, pull, prior_return) = {
            let review = self.pull_review.as_ref()?;
            if review.draft_mode {
                return None;
            }
            let target = review.target.as_ref()?;
            (
                review.session_id.clone(),
                target.pull.clone(),
                review.prior_return.clone(),
            )
        };
        let account_info = self
            .pull_review
            .as_ref()
            .map(|r| {
                (
                    r.account_id.clone(),
                    r.account_label.clone(),
                    r.disconnected,
                )
            })
            .unwrap_or((None, None, false));
        let generation = self.next_review_generation();
        let request_id = self.next_review_request_id();
        let target_repo = (pull.owner.clone(), pull.repo.clone());
        self.pull_review = Some(PullReviewState {
            session_id: session_id.clone(),
            account_id: account_info.0,
            account_label: account_info.1,
            target: None,
            request_generation: generation,
            active_section: zeal_protocol::ReviewSection::Checks,
            checks: ReviewChecksPageState::default(),
            discussion: ReviewDiscussionPageState::default(),
            resolved_head_sha: None,
            expanded_check_ids: std::collections::BTreeSet::new(),
            job_logs: std::collections::BTreeMap::new(),
            selected_feedback: Vec::new(),
            feedback: ReviewFeedbackPanelState::default(),
            mutation: PullMutationPanelState::default(),
            disconnected: account_info.2,
            unlinked: false,
            draft_mode: true,
            draft_dirty: false,
            draft_origin: Some(target_repo.clone()),
            draft_branch: self.pull_branch.clone(),
            draft: PullDraftState {
                loading: true,
                pending_request_id: Some(request_id),
                existing_pull: Some(pull.clone()),
                selected_remote: Some(target_repo.clone()),
                ..PullDraftState::default()
            },
            return_to_review: Some(pull.clone()),
            prior_return,
        });
        self.input_focus = InputFocus::PullReview;
        Some(ClientCommand::BuildPullDraft {
            request_id,
            session_id,
            target_repo: Some(Box::new(target_repo)),
            base_branch: None,
            head_owner: None,
            head_repo: None,
            head_branch: None,
            existing_pull: Some(Box::new(pull)),
        })
    }

    /// Rebuilds the active PR draft from session evidence, prompting first if edits exist.
    pub fn rebuild_pull_draft(&mut self) -> Option<ClientCommand> {
        let should_confirm = self
            .pull_review
            .as_ref()
            .is_some_and(|r| r.draft_mode && r.draft_dirty);
        if should_confirm {
            if let Some(review) = self.pull_review.as_mut() {
                review.draft.discard_confirm = true;
                review.draft.pending_discard_action = Some(PendingDraftDiscard::RebuildDraft);
            }
            return None;
        }
        self.build_draft_command_from_state()
    }

    /// Selects an explicit target GitHub remote `(owner, repo)` in the PR draft view.
    pub fn select_draft_remote(&mut self, owner: String, repo: String) -> Option<ClientCommand> {
        let should_confirm = self
            .pull_review
            .as_ref()
            .is_some_and(|r| r.draft_mode && r.draft_dirty);
        if should_confirm {
            if let Some(review) = self.pull_review.as_mut() {
                review.draft.discard_confirm = true;
                review.draft.pending_discard_action =
                    Some(PendingDraftDiscard::SelectRemote(owner, repo));
            }
            return None;
        }
        if let Some(review) = self.pull_review.as_mut()
            && review.draft_mode
        {
            review.draft.selected_remote = Some((owner, repo));
        }
        self.build_draft_command_from_state()
    }

    fn build_draft_command_from_state(&mut self) -> Option<ClientCommand> {
        let request_id = self.next_review_request_id();
        let review = self.pull_review.as_mut()?;
        if !review.draft_mode {
            return None;
        }
        let non_empty = |s: &str| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        review.draft.loading = true;
        review.draft.pending_request_id = Some(request_id);
        review.draft.error = None;
        review.draft.discard_confirm = false;
        review.draft.pending_discard_action = None;
        Some(ClientCommand::BuildPullDraft {
            request_id,
            session_id: review.session_id.clone(),
            target_repo: review.draft.selected_remote.clone().map(Box::new),
            base_branch: non_empty(&review.draft.base_branch),
            head_owner: non_empty(&review.draft.head_owner),
            head_repo: non_empty(&review.draft.head_repo),
            head_branch: non_empty(&review.draft.head_branch),
            existing_pull: review.draft.existing_pull.clone().map(Box::new),
        })
    }

    /// Returns `true` when an editable field inside PR draft mode currently owns focus.
    #[must_use]
    pub fn is_draft_field_focused(&self) -> bool {
        self.pull_review
            .as_ref()
            .is_some_and(|r| r.draft_mode && r.draft.focused_field != PullDraftField::None)
    }

    /// Focuses one editable field inside the PR draft view and places the cursor at its end.
    pub fn focus_draft_field(&mut self, field: PullDraftField) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if !review.draft_mode {
            return;
        }
        review.draft.focused_field = field;
        let text = review.draft.field_text(field);
        let last_line = text.split('\n').count().saturating_sub(1);
        review.draft.cursor = crate::text_cursor::TextCursor::at_line_end(text, last_line);
        self.input_focus = InputFocus::PullReview;
    }

    /// Cycles keyboard focus across editable PR draft fields (`Tab` / `Shift+Tab`).
    pub fn cycle_draft_field(&mut self, backwards: bool) {
        const ORDER: [PullDraftField; 4] = [
            PullDraftField::BaseBranch,
            PullDraftField::HeadBranch,
            PullDraftField::Title,
            PullDraftField::Body,
        ];
        let current = self
            .pull_review
            .as_ref()
            .filter(|r| r.draft_mode)
            .map(|r| r.draft.focused_field)
            .unwrap_or(PullDraftField::None);
        let idx = ORDER.iter().position(|f| *f == current);
        let next = match (idx, backwards) {
            (None, false) => ORDER[0],
            (None, true) => ORDER[ORDER.len() - 1],
            (Some(i), false) => ORDER[(i + 1) % ORDER.len()],
            (Some(i), true) => ORDER[(i + ORDER.len() - 1) % ORDER.len()],
        };
        self.focus_draft_field(next);
    }

    /// Edits the currently focused PR draft field via `TextCursor` and updates `draft_dirty`.
    pub fn edit_draft_at_cursor(
        &mut self,
        edit: impl FnOnce(&mut crate::text_cursor::TextCursor, &mut String),
    ) -> bool {
        let Some(review) = self.pull_review.as_mut() else {
            return false;
        };
        if !review.draft_mode || review.draft.discard_confirm {
            return false;
        }
        let field = review.draft.focused_field;
        let mut cursor = review.draft.cursor;
        let Some(buf) = review.draft.focused_text_mut() else {
            return false;
        };
        edit(&mut cursor, buf);
        review.draft.cursor = cursor;
        if matches!(field, PullDraftField::Title | PullDraftField::Body) {
            review.draft_dirty = review.draft.has_unsaved_edits();
        }
        if review.mutation.has_active_preview() {
            review.mutation.clear_preview();
        }
        true
    }

    /// Dismisses the inline discard-draft confirmation and keeps editing.
    pub fn keep_editing_draft(&mut self) -> bool {
        let Some(review) = self.pull_review.as_mut() else {
            return false;
        };
        if !review.draft.discard_confirm {
            return false;
        }
        review.draft.discard_confirm = false;
        review.draft.pending_discard_action = None;
        true
    }

    /// Confirms discarding unsaved PR draft edits and executes the deferred action.
    pub fn confirm_discard_draft(&mut self) -> Vec<ClientCommand> {
        let pending = {
            let Some(review) = self.pull_review.as_mut() else {
                return Vec::new();
            };
            review.draft.discard_confirm = false;
            review.draft_dirty = false;
            review.draft.pending_discard_action.take()
        };
        match pending {
            Some(PendingDraftDiscard::CloseReview) => {
                if let Some(key) = self
                    .pull_review
                    .as_ref()
                    .and_then(|r| r.return_to_review.clone())
                {
                    return self.open_pull_review(key);
                }
                let _ = self.close_pull_review();
                Vec::new()
            }
            Some(PendingDraftDiscard::OpenPull(key)) => self.open_pull_review(key),
            Some(PendingDraftDiscard::OpenPreparePr) => self.open_prepare_pr(),
            Some(PendingDraftDiscard::RebuildDraft) => {
                self.build_draft_command_from_state().into_iter().collect()
            }
            Some(PendingDraftDiscard::SelectRemote(owner, repo)) => {
                if let Some(review) = self.pull_review.as_mut()
                    && review.draft_mode
                {
                    review.draft.selected_remote = Some((owner, repo));
                }
                self.build_draft_command_from_state().into_iter().collect()
            }
            None => Vec::new(),
        }
    }

    /// Closes GitHub PR Review and restores the prior Right Pane tab/split/focus snapshot.
    /// Returns `false` if Review is not open or holds an unsaved dirty draft.
    pub fn close_pull_review(&mut self) -> bool {
        if let Some(review) = self.pull_review.as_mut()
            && review.draft_mode
            && review.draft_dirty
        {
            review.draft.discard_confirm = true;
            review.draft.pending_discard_action = Some(PendingDraftDiscard::CloseReview);
            return false;
        }
        let return_to = self
            .pull_review
            .as_ref()
            .and_then(|r| r.return_to_review.clone());
        if let Some(key) = return_to {
            let _ = self.open_pull_review(key);
            return true;
        }
        let Some(review) = self.pull_review.take() else {
            return false;
        };
        let _ = self.next_review_generation();
        let prior = review.prior_return;
        self.right_pane_open = prior.right_pane_open;
        self.saved_panes_before_focus = prior.saved_panes_before_focus;
        self.right_pane.restore_view_snapshot(prior.right_pane);
        self.input_focus = prior.input_focus;
        true
    }

    /// Handles `Escape` while GitHub PR Review is open, unwinding one level
    /// (dismissing mutation confirmation, discard confirmation, then feedback preview,
    /// before closing the view).
    pub fn handle_pull_review_escape(&mut self) -> bool {
        if self.pull_review.is_none() {
            return false;
        }
        if self.cancel_pull_mutation().is_some() {
            return true;
        }
        if self.keep_editing_draft() {
            return true;
        }
        if self.cancel_feedback_preview() {
            return true;
        }
        if !self.close_pull_review() {
            // Dirty draft triggered inline discard confirmation — consume Escape.
            return self
                .pull_review
                .as_ref()
                .is_some_and(|r| r.draft.discard_confirm);
        }
        true
    }

    /// Selects the merge method (`merge` / `squash` / `rebase`) for a separate Merge PR preview.
    pub fn set_pull_merge_method(&mut self, method: zeal_protocol::PullMergeMethod) {
        if let Some(review) = self.pull_review.as_mut() {
            if review.mutation.confirming {
                return;
            }
            review.mutation.merge_method = method;
            review.mutation.clear_preview();
        }
    }

    /// Prepares a Create or Update PR mutation preview from the active draft.
    pub fn prepare_draft_mutation(&mut self) -> Option<ClientCommand> {
        let request_id = self.next_review_request_id();
        let review = self.pull_review.as_mut()?;
        if !review.draft_mode
            || review.disconnected
            || review.mutation.confirming
            || review.mutation.unresolved_unknown
        {
            return None;
        }
        let account_id = review.account_id.clone()?;
        let session_id = review.session_id.clone();
        let intent = if let Some(ref pull) = review.draft.existing_pull {
            if !review.draft.has_remote_diff() {
                review.mutation.prepare_error =
                    Some("Edit title or description before previewing an update.".to_string());
                return None;
            }
            let head_sha = review
                .draft
                .evidence
                .as_ref()
                .and_then(|ev| ev.head_sha.clone())
                .or_else(|| review.resolved_head_sha.clone())?;
            let orig_title = review.draft.original_title.clone()?;
            let orig_body = review.draft.original_body.clone()?;
            review.mutation.unresolved_repo = Some((pull.owner.clone(), pull.repo.clone()));
            review.mutation.unresolved_pull = Some(pull.clone());
            zeal_protocol::PullIntent::Update {
                pull: pull.clone(),
                expected_head_sha: head_sha,
                original_title: orig_title,
                original_body: orig_body,
                new_title: review.draft.title.clone(),
                new_body: review.draft.body.clone(),
            }
        } else {
            let ev = review.draft.evidence.as_ref()?;
            if !ev.head_published {
                review.mutation.prepare_error =
                    Some("Publish the head branch before creating a pull request.".to_string());
                return None;
            }
            let (repo_owner, repo_name) = review
                .draft
                .selected_remote
                .clone()
                .or_else(|| ev.target_repo.clone())?;
            let head_sha = ev.head_sha.clone()?;
            let base_branch = review.draft.base_branch.trim().to_string();
            let head_branch = review.draft.head_branch.trim().to_string();
            let head_owner = if review.draft.head_owner.trim().is_empty() {
                repo_owner.clone()
            } else {
                review.draft.head_owner.trim().to_string()
            };
            let head_repo = if review.draft.head_repo.trim().is_empty() {
                repo_name.clone()
            } else {
                review.draft.head_repo.trim().to_string()
            };
            if base_branch.is_empty()
                || head_branch.is_empty()
                || review.draft.title.trim().is_empty()
            {
                review.mutation.prepare_error = Some(
                    "Repository, base branch, head branch, and title are required.".to_string(),
                );
                return None;
            }
            review.mutation.unresolved_repo = Some((repo_owner.clone(), repo_name.clone()));
            review.mutation.unresolved_pull = None;
            review.mutation.unresolved_base = Some(base_branch.clone());
            review.mutation.unresolved_head_owner = Some(head_owner.clone());
            review.mutation.unresolved_head_repo = Some(head_repo.clone());
            review.mutation.unresolved_head_branch = Some(head_branch.clone());
            zeal_protocol::PullIntent::Create {
                repo_owner,
                repo_name,
                base_branch,
                head_owner,
                head_repo,
                head_branch,
                head_sha,
                title: review.draft.title.clone(),
                body: review.draft.body.clone(),
            }
        };
        review.mutation.preparing = true;
        review.mutation.pending_request_id = Some(request_id);
        review.mutation.preview = None;
        review.mutation.cancel_focused = true;
        review.mutation.prepare_error = None;
        Some(ClientCommand::PreparePullMutation {
            request_id,
            session_id,
            account_id,
            intent: Box::new(intent),
        })
    }

    /// Prepares a separate Merge PR mutation preview for the currently open pull request.
    pub fn prepare_merge_mutation(&mut self) -> Option<ClientCommand> {
        let request_id = self.next_review_request_id();
        let review = self.pull_review.as_mut()?;
        if review.draft_mode
            || review.disconnected
            || review.unlinked
            || review.mutation.confirming
            || review.mutation.unresolved_unknown
        {
            return None;
        }
        let target = review.target.clone()?;
        let head_sha = review.resolved_head_sha.clone()?;
        let base_branch = self
            .pulls
            .iter()
            .find(|r| r.link.key.identity_key() == target.pull.identity_key())
            .and_then(|r| r.metadata.as_ref())
            .map(|m| m.base_branch.clone())
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| "main".to_string());
        let method = review.mutation.merge_method;
        review.mutation.unresolved_repo =
            Some((target.pull.owner.clone(), target.pull.repo.clone()));
        review.mutation.unresolved_pull = Some(target.pull.clone());
        review.mutation.preparing = true;
        review.mutation.pending_request_id = Some(request_id);
        review.mutation.preview = None;
        review.mutation.cancel_focused = true;
        review.mutation.prepare_error = None;
        Some(ClientCommand::PreparePullMutation {
            request_id,
            session_id: target.session_id,
            account_id: target.account_id,
            intent: Box::new(zeal_protocol::PullIntent::Merge {
                pull: target.pull,
                base_branch,
                expected_head_sha: head_sha,
                method,
            }),
        })
    }

    /// Cancels the active PR mutation confirmation and returns a server cancel command if needed.
    /// Returns `Some(None)` if a local preparing/error state was dismissed without a preview ID.
    pub fn cancel_pull_mutation(&mut self) -> Option<Option<ClientCommand>> {
        let review = self.pull_review.as_mut()?;
        if review.mutation.confirming {
            return Some(None);
        }
        if !review.mutation.has_active_preview() && review.mutation.prepare_error.is_none() {
            return None;
        }
        let preview_id = review.mutation.preview.take().map(|p| p.preview_id);
        review.mutation.clear_preview();
        Some(preview_id.map(|preview_id| ClientCommand::CancelPullMutation { preview_id }))
    }

    /// Confirms and dispatches the active single-use PR mutation preview.
    pub fn confirm_pull_mutation(&mut self) -> Option<ClientCommand> {
        let review = self.pull_review.as_mut()?;
        if review.disconnected || review.mutation.confirming {
            return None;
        }
        let preview = review.mutation.preview.as_ref()?;
        let preview_id = preview.preview_id.clone();
        review.mutation.confirming = true;
        review.mutation.prepare_error = None;
        Some(ClientCommand::ConfirmPullMutation { preview_id })
    }

    /// Requests read-only reconciliation after an `OutcomeUnknown` mutation.
    pub fn reconcile_pull_mutation(&mut self) -> Option<ClientCommand> {
        let request_id = self.next_review_request_id();
        let review = self.pull_review.as_mut()?;
        if review.disconnected || review.mutation.reconciling {
            return None;
        }
        let account_id = review.account_id.clone()?;
        let target_repo = review.mutation.unresolved_repo.clone()?;
        review.mutation.reconciling = true;
        review.mutation.pending_request_id = Some(request_id);
        Some(ClientCommand::ReconcilePullMutation {
            request_id,
            session_id: review.session_id.clone(),
            account_id,
            target_repo: Box::new(target_repo),
            pull: review.mutation.unresolved_pull.clone().map(Box::new),
            base_branch: review.mutation.unresolved_base.clone(),
            head_owner: review.mutation.unresolved_head_owner.clone(),
            head_repo: review.mutation.unresolved_head_repo.clone(),
            head_branch: review.mutation.unresolved_head_branch.clone(),
        })
    }

    /// Links a created or discovered PR key to the active session via the #95 link path.
    pub fn link_mutation_pull(
        &mut self,
        key: zeal_protocol::PullKey,
        source: zeal_protocol::PullSource,
    ) -> Option<ClientCommand> {
        let session_id = self.pull_review.as_ref()?.session_id.clone();
        Some(ClientCommand::SetSessionPull {
            session_id,
            key,
            linked: true,
            source: Some(source),
        })
    }

    /// Toggles keyboard focus between Cancel (default) and Confirm inside the mutation dialog.
    pub fn toggle_pull_mutation_focus(&mut self) {
        if let Some(review) = self.pull_review.as_mut()
            && review.mutation.preview.is_some()
        {
            review.mutation.cancel_focused = !review.mutation.cancel_focused;
        }
    }

    fn apply_pull_mutation_prepared(
        &mut self,
        request_id: u64,
        preview: Option<zeal_protocol::PendingPullPreview>,
        error: Option<String>,
    ) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if review.mutation.pending_request_id != Some(request_id) {
            return;
        }
        review.mutation.preparing = false;
        review.mutation.pending_request_id = None;
        review.mutation.cancel_focused = true;
        review.mutation.preview = preview;
        review.mutation.prepare_error = error;
    }

    fn apply_pull_mutation_cancelled(&mut self, preview_id: String, _cancelled: bool) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if review
            .mutation
            .preview
            .as_ref()
            .is_some_and(|p| p.preview_id == preview_id)
        {
            review.mutation.clear_preview();
        }
    }

    fn apply_pull_mutation_result(
        &mut self,
        preview_id: Option<String>,
        request_id: Option<u64>,
        outcome: zeal_protocol::PullMutationOutcome,
    ) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        let matches_preview = preview_id.as_deref().is_some_and(|id| {
            review
                .mutation
                .preview
                .as_ref()
                .is_some_and(|p| p.preview_id == id)
        });
        let matches_req = request_id.is_some() && review.mutation.pending_request_id == request_id;
        if !matches_preview
            && !matches_req
            && !review.mutation.confirming
            && !review.mutation.reconciling
        {
            return;
        }
        review.mutation.confirming = false;
        review.mutation.reconciling = false;
        review.mutation.pending_request_id = None;
        review.mutation.preview = None;
        review.mutation.cancel_focused = true;
        match &outcome {
            zeal_protocol::PullMutationOutcome::OutcomeUnknown {
                target_repo, pull, ..
            } => {
                review.mutation.unresolved_unknown = true;
                review.mutation.unresolved_repo = Some(target_repo.clone());
                review.mutation.unresolved_pull = pull.clone();
            }
            zeal_protocol::PullMutationOutcome::Succeeded {
                head_sha,
                link_error,
                ..
            } => {
                review.mutation.unresolved_unknown = false;
                if link_error.is_none() && review.draft_mode {
                    review.draft_dirty = false;
                    review.draft.initial_title = review.draft.title.clone();
                    review.draft.initial_body = review.draft.body.clone();
                    if review.draft.existing_pull.is_some() {
                        review.draft.original_title = Some(review.draft.title.clone());
                        review.draft.original_body = Some(review.draft.body.clone());
                    }
                }
                if let Some(sha) = head_sha.as_ref() {
                    review.resolved_head_sha = Some(sha.clone());
                }
            }
            zeal_protocol::PullMutationOutcome::AlreadyExists { .. }
            | zeal_protocol::PullMutationOutcome::PreconditionFailed { .. } => {
                review.mutation.unresolved_unknown = false;
            }
            zeal_protocol::PullMutationOutcome::Rejected { .. } => {}
        }
        review.mutation.last_outcome = Some(outcome);
    }

    /// Toggles selection of one feedback source for explicit preview/send.
    pub fn toggle_feedback_source(&mut self, source: zeal_protocol::FeedbackSourceId) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if review.draft_mode || review.disconnected || review.unlinked || review.feedback.sending {
            return;
        }
        if let Some(pos) = review.selected_feedback.iter().position(|s| s == &source) {
            review.selected_feedback.remove(pos);
        } else {
            review.selected_feedback.push(source);
        }
        review.feedback = ReviewFeedbackPanelState::default();
    }

    /// Clears selected feedback sources without touching the composer draft.
    pub fn clear_feedback_selection(&mut self) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if review.feedback.sending {
            return;
        }
        review.selected_feedback.clear();
        review.feedback = ReviewFeedbackPanelState::default();
    }

    /// Requests a bounded preview of selected review feedback without sending a turn.
    pub fn request_feedback_preview(&mut self) -> Option<ClientCommand> {
        let (target, head_sha, sources) = {
            let review = self.pull_review.as_ref()?;
            if review.draft_mode
                || review.disconnected
                || review.unlinked
                || review.feedback.sending
                || review.selected_feedback.is_empty()
            {
                return None;
            }
            (
                review.target.clone()?,
                review.resolved_head_sha.clone()?,
                review.selected_feedback.clone(),
            )
        };
        let request_id = self.next_review_request_id();
        if let Some(review) = self.pull_review.as_mut() {
            review.feedback = ReviewFeedbackPanelState {
                open: true,
                loading: true,
                sending: false,
                pending_request_id: Some(request_id),
                preview: None,
                error: None,
                sent_notice: None,
            };
        }
        Some(ClientCommand::PreviewReviewFeedback {
            request_id,
            target,
            head_sha,
            sources,
        })
    }

    /// Dismisses the feedback preview while retaining selection and composer draft.
    pub fn cancel_feedback_preview(&mut self) -> bool {
        let Some(review) = self.pull_review.as_mut() else {
            return false;
        };
        if !review.feedback.open && !review.feedback.loading {
            return false;
        }
        if review.feedback.sending {
            return true;
        }
        review.feedback = ReviewFeedbackPanelState::default();
        true
    }

    /// Explicitly sends the currently previewed feedback excerpt once.
    pub fn send_feedback_preview(&mut self) -> Option<ClientCommand> {
        let review = self.pull_review.as_mut()?;
        if review.draft_mode || review.disconnected || review.unlinked || review.feedback.sending {
            return None;
        }
        let preview_id = review.feedback.preview.as_ref()?.preview_id.clone();
        review.feedback.sending = true;
        review.feedback.error = None;
        review.feedback.sent_notice = None;
        Some(ClientCommand::SendReviewFeedback { preview_id })
    }

    /// Switches between Checks and Discussion inside the active PR Review view,
    /// fetching the section's first page on demand if not loaded yet.
    pub fn set_review_section(
        &mut self,
        section: zeal_protocol::ReviewSection,
    ) -> Option<ClientCommand> {
        let (target, generation, should_fetch) = {
            let review = self.pull_review.as_mut()?;
            if review.draft_mode {
                return None;
            }
            review.active_section = section;
            if review.disconnected || review.unlinked {
                return None;
            }
            let target = review.target.clone()?;
            let should_fetch = match section {
                zeal_protocol::ReviewSection::Checks => {
                    if review.checks.page.is_none() && !review.checks.loading {
                        review.checks.loading = true;
                        review.checks.failure = None;
                        review.checks.message = None;
                        true
                    } else {
                        false
                    }
                }
                zeal_protocol::ReviewSection::Discussion => {
                    if review.discussion.page.is_none() && !review.discussion.loading {
                        review.discussion.loading = true;
                        review.discussion.failure = None;
                        review.discussion.message = None;
                        true
                    } else {
                        false
                    }
                }
            };
            (target, review.request_generation, should_fetch)
        };
        if should_fetch {
            Some(self.build_review_details_command(target, generation, section, 1))
        } else {
            None
        }
    }

    /// Refreshes the active section of the open PR Review view on a new generation.
    pub fn refresh_pull_review(&mut self) -> Option<ClientCommand> {
        let generation = self.next_review_generation();
        let (target, section) = {
            let review = self.pull_review.as_mut()?;
            if review.draft_mode || review.disconnected || review.unlinked {
                return None;
            }
            let target = review.target.clone()?;
            review.request_generation = generation;
            let section = review.active_section;
            match section {
                zeal_protocol::ReviewSection::Checks => {
                    review.checks.loading = true;
                    review.checks.loading_more = false;
                    review.checks.failure = None;
                    review.checks.message = None;
                }
                zeal_protocol::ReviewSection::Discussion => {
                    review.discussion.loading = true;
                    review.discussion.loading_more = false;
                    review.discussion.failure = None;
                    review.discussion.message = None;
                }
            }
            (target, section)
        };
        Some(self.build_review_details_command(target, generation, section, 1))
    }

    /// Retries loading the active section of the open PR Review view.
    pub fn review_retry(&mut self) -> Option<ClientCommand> {
        self.refresh_pull_review()
    }

    /// Requests the next page of the active section (`Load more`).
    pub fn load_more_review_page(&mut self) -> Option<ClientCommand> {
        let (target, generation, section, next_page) = {
            let review = self.pull_review.as_mut()?;
            if review.draft_mode || review.disconnected || review.unlinked {
                return None;
            }
            let target = review.target.clone()?;
            let section = review.active_section;
            let next_page = match section {
                zeal_protocol::ReviewSection::Checks => {
                    let page = review.checks.page.as_ref()?;
                    if !page.has_more || review.checks.loading_more {
                        return None;
                    }
                    review.checks.loading_more = true;
                    review.checks.failure = None;
                    review.checks.message = None;
                    page.page.saturating_add(1)
                }
                zeal_protocol::ReviewSection::Discussion => {
                    let page = review.discussion.page.as_ref()?;
                    if !page.has_more || review.discussion.loading_more {
                        return None;
                    }
                    review.discussion.loading_more = true;
                    review.discussion.failure = None;
                    review.discussion.message = None;
                    page.page.saturating_add(1)
                }
            };
            (target, review.request_generation, section, next_page)
        };
        Some(self.build_review_details_command(target, generation, section, next_page))
    }

    /// Toggles expansion of a check run row inside the active PR Review view.
    pub fn toggle_check_expanded(&mut self, check_id: u64) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if !review.expanded_check_ids.remove(&check_id) {
            review.expanded_check_ids.insert(check_id);
        }
    }

    /// Requests a bounded, redacted Actions job log excerpt for the resolved head SHA.
    pub fn request_job_log_excerpt(
        &mut self,
        run_id: u64,
        run_attempt: u32,
        job_id: u64,
    ) -> Option<ClientCommand> {
        let (target, generation, head_sha) = {
            let review = self.pull_review.as_mut()?;
            if review.draft_mode || review.disconnected || review.unlinked {
                return None;
            }
            let target = review.target.clone()?;
            let head_sha = review.resolved_head_sha.clone()?;
            let key = (head_sha.clone(), job_id);
            review.job_logs.insert(
                key,
                ReviewJobLogState {
                    head_sha: head_sha.clone(),
                    run_id,
                    run_attempt,
                    job_id,
                    loading: true,
                    excerpt: None,
                    failure: None,
                    message: None,
                    safe_url: None,
                },
            );
            (target, review.request_generation, head_sha)
        };
        let request_id = self.next_review_request_id();
        Some(ClientCommand::GetPullJobLogExcerpt {
            request_id,
            generation,
            target,
            head_sha,
            run_id,
            run_attempt,
            job_id,
        })
    }

    fn clear_active_review_for_session_switch(&mut self) {
        if self.pull_review.take().is_some() {
            let _ = self.next_review_generation();
        }
    }

    fn clear_active_review_for_disconnect(&mut self) {
        let generation = self.next_review_generation();
        if let Some(review) = self.pull_review.as_mut() {
            review.clear_private_details();
            review.disconnected = true;
            review.request_generation = generation;
        }
    }

    fn sync_active_review_with_pulls(&mut self) {
        let should_unlink = self.pull_review.as_ref().is_some_and(|review| {
            !review.draft_mode
                && review.target.as_ref().is_some_and(|target| {
                    !self
                        .pulls
                        .iter()
                        .any(|r| r.link.key.identity_key() == target.pull.identity_key())
                })
        });
        if should_unlink {
            let generation = self.next_review_generation();
            if let Some(review) = self.pull_review.as_mut() {
                review.clear_private_details();
                review.unlinked = true;
                review.request_generation = generation;
            }
        }
    }

    fn sync_active_review_with_accounts(&mut self) {
        let Some(active_account_id) = self.pull_review.as_ref().and_then(|r| r.account_id.clone())
        else {
            return;
        };
        let matching = self
            .settings
            .github_accounts
            .iter()
            .find(|a| a.account_id == active_account_id)
            .cloned();
        match matching {
            Some(acc) if !acc.disconnected && acc.read_configured => {
                if let Some(review) = self.pull_review.as_mut() {
                    review.account_label = Some(acc.label);
                    review.disconnected = false;
                }
            }
            Some(acc) => {
                let generation = self.next_review_generation();
                if let Some(review) = self.pull_review.as_mut() {
                    review.account_label = Some(acc.label);
                    review.clear_private_details();
                    review.disconnected = true;
                    review.request_generation = generation;
                }
            }
            None => {
                let generation = self.next_review_generation();
                if let Some(review) = self.pull_review.as_mut() {
                    review.clear_private_details();
                    review.disconnected = true;
                    review.request_generation = generation;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_pull_review_details(
        &mut self,
        generation: u64,
        target: zeal_protocol::ReviewTarget,
        resolved_head_sha: Option<String>,
        section: zeal_protocol::ReviewSection,
        checks: Option<zeal_protocol::ChecksPage>,
        discussion: Option<zeal_protocol::DiscussionPage>,
        failure: Option<zeal_protocol::ReviewFailureKind>,
        message: Option<String>,
        safe_url: Option<String>,
        fetched_at_unix: i64,
    ) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if review.draft_mode || review.disconnected || review.unlinked {
            return;
        }
        if review.request_generation != generation {
            return;
        }
        let Some(active_target) = review.target.as_ref() else {
            return;
        };
        if active_target.session_id != target.session_id
            || active_target.account_id != target.account_id
            || active_target.pull.identity_key() != target.pull.identity_key()
        {
            return;
        }
        if let Some(new_sha) = resolved_head_sha.filter(|s| !s.is_empty()) {
            if review.resolved_head_sha.as_deref() != Some(new_sha.as_str()) {
                review.job_logs.retain(|(sha, _), _| sha == &new_sha);
                if review.resolved_head_sha.is_some() {
                    review.expanded_check_ids.clear();
                    review.selected_feedback.clear();
                    review.feedback = ReviewFeedbackPanelState::default();
                }
                review.resolved_head_sha = Some(new_sha);
            }
        }
        match section {
            zeal_protocol::ReviewSection::Checks => {
                review.checks.loading = false;
                review.checks.loading_more = false;
                review.checks.failure = failure;
                review.checks.message = message;
                if safe_url.is_some() {
                    review.checks.safe_url = safe_url;
                }
                if let Some(new_page) = checks {
                    review.checks.fetched_at_unix = Some(fetched_at_unix);
                    review.checks.page_number = new_page.page;
                    if new_page.page > 1
                        && let Some(existing) = review.checks.page.as_mut()
                    {
                        existing.page = new_page.page;
                        existing.per_page = new_page.per_page;
                        existing.has_more = new_page.has_more;
                        existing.truncated |= new_page.truncated;
                        for run in new_page.check_runs {
                            if !existing.check_runs.iter().any(|r| r.id == run.id) {
                                existing.check_runs.push(run);
                            }
                        }
                        for st in new_page.legacy_statuses {
                            if !existing.legacy_statuses.iter().any(|s| s.id == st.id) {
                                existing.legacy_statuses.push(st);
                            }
                        }
                        for job in new_page.unmatched_jobs {
                            if !existing
                                .unmatched_jobs
                                .iter()
                                .any(|j| j.job_id == job.job_id)
                            {
                                existing.unmatched_jobs.push(job);
                            }
                        }
                    } else {
                        review.checks.page = Some(new_page);
                    }
                }
            }
            zeal_protocol::ReviewSection::Discussion => {
                review.discussion.loading = false;
                review.discussion.loading_more = false;
                review.discussion.failure = failure;
                review.discussion.message = message;
                if safe_url.is_some() {
                    review.discussion.safe_url = safe_url;
                }
                if let Some(new_page) = discussion {
                    review.discussion.fetched_at_unix = Some(fetched_at_unix);
                    review.discussion.page_number = new_page.page;
                    if new_page.page > 1
                        && let Some(existing) = review.discussion.page.as_mut()
                    {
                        existing.page = new_page.page;
                        existing.per_page = new_page.per_page;
                        existing.has_more = new_page.has_more;
                        existing.truncated |= new_page.truncated;
                        for r in new_page.requested_reviewers {
                            if !existing.requested_reviewers.contains(&r) {
                                existing.requested_reviewers.push(r);
                            }
                        }
                        for rev in new_page.reviews {
                            if !existing.reviews.iter().any(|x| x.id == rev.id) {
                                existing.reviews.push(rev);
                            }
                        }
                        for c in new_page.issue_comments {
                            if !existing.issue_comments.iter().any(|x| x.id == c.id) {
                                existing.issue_comments.push(c);
                            }
                        }
                        for t in new_page.threads {
                            if !existing.threads.iter().any(|x| x.root.id == t.root.id) {
                                existing.threads.push(t);
                            }
                        }
                    } else {
                        review.discussion.page = Some(new_page);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_pull_job_log_excerpt(
        &mut self,
        generation: u64,
        target: zeal_protocol::ReviewTarget,
        head_sha: String,
        job_id: u64,
        excerpt: Option<zeal_protocol::JobLogExcerpt>,
        failure: Option<zeal_protocol::ReviewFailureKind>,
        message: Option<String>,
        safe_url: Option<String>,
    ) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if review.draft_mode || review.disconnected || review.unlinked {
            return;
        }
        if review.request_generation != generation {
            return;
        }
        let Some(active_target) = review.target.as_ref() else {
            return;
        };
        if active_target.session_id != target.session_id
            || active_target.account_id != target.account_id
            || active_target.pull.identity_key() != target.pull.identity_key()
        {
            return;
        }
        if review.resolved_head_sha.as_deref() != Some(head_sha.as_str()) {
            return;
        }
        let (run_id, run_attempt) = excerpt
            .as_ref()
            .map(|e| (e.run_id, e.run_attempt))
            .or_else(|| {
                review
                    .job_logs
                    .get(&(head_sha.clone(), job_id))
                    .map(|l| (l.run_id, l.run_attempt))
            })
            .unwrap_or((0, 1));
        review.job_logs.insert(
            (head_sha.clone(), job_id),
            ReviewJobLogState {
                head_sha,
                run_id,
                run_attempt,
                job_id,
                loading: false,
                excerpt,
                failure,
                message,
                safe_url,
            },
        );
    }

    fn apply_review_feedback_preview(
        &mut self,
        request_id: u64,
        preview: Option<zeal_protocol::FeedbackPreview>,
        error: Option<String>,
    ) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if review.draft_mode || review.disconnected || review.unlinked {
            return;
        }
        if review.feedback.pending_request_id != Some(request_id) {
            return;
        }
        review.feedback.loading = false;
        review.feedback.pending_request_id = None;
        review.feedback.preview = preview;
        review.feedback.error = error;
    }

    fn apply_pull_draft_built(
        &mut self,
        request_id: u64,
        session_id: String,
        draft: Option<zeal_protocol::PullDraftEvidence>,
        error: Option<String>,
    ) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        if !review.draft_mode || review.session_id != session_id {
            return;
        }
        if review.draft.pending_request_id != Some(request_id) {
            return;
        }
        review.draft.loading = false;
        review.draft.pending_request_id = None;
        review.draft.error = error;
        if let Some(evidence) = draft {
            review.draft.selected_remote = evidence.target_repo.clone();
            review.draft.base_branch = evidence.base_branch.clone().unwrap_or_default();
            review.draft.head_owner = evidence.head_owner.clone().unwrap_or_default();
            review.draft.head_repo = evidence.head_repo.clone().unwrap_or_default();
            review.draft.head_branch = evidence.head_branch.clone().unwrap_or_default();
            review.draft.title = evidence.suggested_title.clone();
            review.draft.body = evidence.suggested_body.clone();
            review.draft.initial_title = evidence.suggested_title.clone();
            review.draft.initial_body = evidence.suggested_body.clone();
            review.draft.original_title = evidence.original_title.clone();
            review.draft.original_body = evidence.original_body.clone();
            review.draft.existing_pull = evidence.existing_pull.clone();
            review.draft.evidence = Some(evidence);
            review.draft_dirty = false;
        }
    }

    fn apply_review_feedback_sent(
        &mut self,
        preview_id: String,
        sent: bool,
        error: Option<String>,
    ) {
        let Some(review) = self.pull_review.as_mut() else {
            return;
        };
        let matches_active = review
            .feedback
            .preview
            .as_ref()
            .is_some_and(|p| p.preview_id == preview_id);
        if !matches_active {
            return;
        }
        review.feedback.sending = false;
        if sent {
            review.selected_feedback.clear();
            review.feedback = ReviewFeedbackPanelState {
                sent_notice: Some("Sent feedback excerpt to conversation.".to_string()),
                ..ReviewFeedbackPanelState::default()
            };
        } else {
            // Retain selection and preview so the user can retry deliberately.
            review.feedback.error = error.or_else(|| Some("Could not send feedback.".to_string()));
        }
    }

    fn merge_pull_links(&mut self, links: Vec<zeal_protocol::PullLink>) {
        let mut by_key: std::collections::HashMap<
            (String, String, u64),
            zeal_protocol::PullRecord,
        > = self
            .pulls
            .drain(..)
            .map(|r| (r.link.key.identity_key(), r))
            .collect();
        let mut merged: Vec<zeal_protocol::PullRecord> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for link in links {
            let id = link.key.identity_key();
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(mut existing) = by_key.remove(&id) {
                if link.first_seq < existing.link.first_seq {
                    existing.link.first_seq = link.first_seq;
                }
                merged.push(existing);
            } else {
                let url = link.key.canonical_url();
                merged.push(zeal_protocol::PullRecord {
                    link,
                    metadata: None,
                    outcome: None,
                    url,
                });
            }
        }
        merged.sort_by_key(|r| (r.link.first_seq, r.link.key.number));
        self.pulls = merged;
    }

    fn invalidate_changes(&mut self) {
        self.changes_generation = self.changes_generation.wrapping_add(1);
        self.changes_expected_summary = None;
        self.changes_expected_detail.clear();
        self.changes_stale_details.clear();
        self.changes_trailing_refresh = false;
        for diffs in self.right_pane.iter_diffs_mut() {
            diffs.branch.clear_awaited();
        }
    }

    /// Requests a checkout change summary (`path: None`) or inline detail (`path: Some(p)`),
    /// advancing the client generation so late replies from earlier views are dropped.
    pub fn request_changes(&mut self, path: Option<String>) -> ClientCommand {
        let session_id = self.active_session_id.clone().unwrap_or_default();
        self.changes_generation = self.changes_generation.wrapping_add(1);
        let generation = self.changes_generation;
        if let Some(ref p) = path {
            self.changes_expected_detail.retain(|(.., path)| path != p);
            self.changes_expected_detail
                .push((session_id.clone(), generation, p.clone()));
        } else {
            self.changes_expected_summary = Some((session_id.clone(), generation));
            self.changes_trailing_refresh = false;
        }
        ClientCommand::GetSessionChanges {
            session_id,
            generation,
            path,
        }
    }

    /// Coalesced summary refresh: keeps at most one summary in flight and one trailing refresh.
    pub fn request_summary_refresh(&mut self) -> Option<ClientCommand> {
        let active = self.active_session_id.as_deref()?;
        if self
            .changes_expected_summary
            .as_ref()
            .is_some_and(|(sid, _)| sid == active)
        {
            self.changes_trailing_refresh = true;
            return None;
        }
        Some(self.request_changes(None))
    }

    /// Pops a queued trailing summary refresh once the in-flight summary completes.
    pub fn take_trailing_changes_refresh(&mut self) -> Option<ClientCommand> {
        if self.changes_trailing_refresh && self.changes_expected_summary.is_none() {
            self.changes_trailing_refresh = false;
            return Some(self.request_changes(None));
        }
        None
    }

    /// Requests the next open diff that is older than the last summary. The shown diff stays
    /// until the answer arrives. One at a time, because the daemon answers in order and each
    /// diff runs Git: a cancel or an approval must not wait for all of them.
    pub fn take_detail_refresh(&mut self) -> Option<ClientCommand> {
        while !self.changes_stale_details.is_empty() {
            let path = self.changes_stale_details.remove(0);
            // A request in flight answers for this file; replacing it each time could starve it.
            let awaited = self
                .changes_expected_detail
                .iter()
                .any(|(.., awaited)| *awaited == path);
            if !awaited && self.right_pane.active_diffs().changes.is_expanded(&path) {
                return Some(self.request_changes(Some(path)));
            }
        }
        None
    }

    /// Requests a branch comparison summary (`path: None`) or file detail (`path: Some(p)`)
    /// for a specific Review tab, tagging the tab with the awaited generation.
    pub fn request_branch_changes(
        &mut self,
        tab_id: u64,
        path: Option<String>,
    ) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        let next_gen = self.changes_generation.wrapping_add(1);
        let (_, default_base) = self.settings.review_defaults(&self.workspace_root);
        let diffs = self.right_pane.diffs_mut(tab_id)?;
        let cmd = if let Some(p) = path {
            let revisions = diffs.branch.comparison.as_ref()?.revisions.clone()?;
            diffs.branch.expect_detail(next_gen, p.clone());
            ClientCommand::GetBranchChanges {
                session_id,
                generation: next_gen,
                branch: None,
                base: None,
                file: Some(zeal_protocol::BranchFileRequest { path: p, revisions }),
            }
        } else {
            let branch = diffs.branch.branch.clone();
            let base = diffs.branch.base.clone().or(default_base);
            diffs.branch.expect_summary(next_gen);
            ClientCommand::GetBranchChanges {
                session_id,
                generation: next_gen,
                branch,
                base,
                file: None,
            }
        };
        self.changes_generation = next_gen;
        Some(cmd)
    }

    /// Requests the next open branch diff that nobody asked for yet, one at a time.
    pub fn take_branch_detail(&mut self) -> Option<ClientCommand> {
        let tab_id = self.right_pane.active_diffs_tab_id()?;
        let branch = &self.right_pane.diffs(tab_id)?.branch;
        let path = branch.next_unrequested_detail()?;
        self.request_branch_changes(tab_id, Some(path))
    }

    /// Requests a branch comparison summary if the active Review tab is in Branch mode.
    pub fn request_branch_refresh(&mut self) -> Option<ClientCommand> {
        let tab_id = self.right_pane.active_diffs_tab_id()?;
        let (comparison, _) = self.settings.review_defaults(&self.workspace_root);
        let branch = &mut self.right_pane.diffs_mut(tab_id)?.branch;
        if !branch.mode_chosen {
            branch.active = comparison == ReviewComparison::Branch;
        }
        if !branch.active {
            return None;
        }
        self.request_branch_changes(tab_id, None)
    }

    /// The base that the Review tab can save as the default of the open project: one that
    /// was chosen in the tab and is not saved yet.
    #[must_use]
    pub fn project_base_candidate(&self, tab_id: u64) -> Option<String> {
        let base = self.right_pane.diffs(tab_id)?.branch.base.clone()?;
        let saved = self.settings.project_review(&self.workspace_root);
        (self.has_workspace() && saved.and_then(|(_, p)| p.base.as_ref()) != Some(&base))
            .then_some(base)
    }

    /// Saves [`Self::project_base_candidate`] and closes the menu of the tab.
    pub fn save_project_base(&mut self, tab_id: u64) -> Option<ClientCommand> {
        let base = self.project_base_candidate(tab_id)?;
        self.right_pane.diffs_mut(tab_id)?.branch.menu = None;
        let mut defaults = self
            .settings
            .project_review(&self.workspace_root)
            .map(|(_, p)| p.clone())
            .unwrap_or_default();
        defaults.base = Some(base);
        let command = self
            .settings
            .build_set_project_review_command(&self.workspace_root, &defaults);
        if command.is_none() {
            self.status_message = self.settings.feedback_message.clone();
        }
        command
    }

    /// Says that a failed comparison used a configured base, which is why it was not replaced.
    #[must_use]
    pub fn default_base_note(&self, tab_id: u64) -> Option<&'static str> {
        let branch = &self.right_pane.diffs(tab_id)?.branch;
        let Some(ChangesViewState::Unavailable { reason }) = &branch.list.state else {
            return None;
        };
        let base = self.settings.review_defaults(&self.workspace_root).1?;
        let name = base
            .strip_prefix("refs/heads/")
            .or_else(|| base.strip_prefix("refs/remotes/"))?;
        if branch.base.is_some() || !reason.contains(&format!("'{name}'")) {
            return None;
        }
        let project = self.settings.project_review(&self.workspace_root);
        Some(if project.is_some_and(|(_, p)| p.base.is_some()) {
            "This is the default base for this project."
        } else {
            "This is your default base."
        })
    }

    /// Reloads the open Review tab when a settings change gave it other defaults.
    fn apply_review_defaults(&mut self, before: (ReviewComparison, Option<String>)) {
        if self.settings.review_defaults(&self.workspace_root) != before {
            let command = self.request_branch_refresh();
            self.pending_git_commands.extend(command);
        }
    }

    /// Pops any queued follow-up connection commands (such as post-save refreshes).
    pub fn take_connection_commands(&mut self) -> Vec<ClientCommand> {
        std::mem::take(&mut self.pending_connection_commands)
    }

    /// Commands that follow from a change of the Git preferences.
    pub fn take_git_commands(&mut self) -> Vec<ClientCommand> {
        std::mem::take(&mut self.pending_git_commands)
    }

    /// Marks the local backend/model/effort draft selection as needing a sync once
    /// an in-flight `CreateSession` confirms its `session_id`.
    pub fn mark_draft_backend_dirty(&mut self) {
        self.pending_draft_backend_sync = true;
    }

    /// Pops any queued backend sync commands (e.g. draft effort selected before `SessionCreated`).
    pub fn take_backend_commands(&mut self) -> Vec<ClientCommand> {
        std::mem::take(&mut self.pending_backend_commands)
    }

    /// The page shows the location that is configured, so it asks again after a change.
    fn refresh_git_preferences(&mut self) {
        if self.settings.open && self.settings.section == SettingsSection::GitWorktrees {
            self.pending_git_commands.extend(
                self.settings
                    .build_git_preferences_command(&self.workspace_root),
            );
        }
    }

    fn apply_repo_pull_discovery(&mut self, repos: Vec<RepoPullDiscovery>) {
        let origin = self.pull_origin.clone();
        // Without the page or the repository, the change cannot be ruled out here.
        let mut changed = true;
        if let Some(preferences) = self.settings.git_preferences.as_mut() {
            let policy = |preferences: &GitPreferences| {
                origin
                    .as_ref()
                    .map(|(owner, repo)| preferences.policy(owner, repo))
            };
            let before = policy(preferences);
            preferences.repos = repos;
            changed = origin.is_none() || before != policy(preferences);
        }
        // The open chat follows the choice for its repository.
        if changed && self.active_session_id.is_some() {
            let command = self.request_pulls(false);
            self.pending_git_commands.push(command);
        }
    }

    fn reset_for_session(&mut self, session_id: String) {
        self.save_active_composer_draft();
        self.leave_session();
        let prev_workspace = self.workspace_root.clone();
        if let Some(summary) = self
            .sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .cloned()
        {
            self.session_title = summary.title;
            self.active_backend = summary.active_backend;
            self.model = summary.model;
            self.acp_agent = summary.acp_agent;
            self.reasoning_effort = summary.reasoning_effort;
            self.set_account(summary.account);
            self.autonomy_mode = summary.autonomy_mode;
            self.workspace_root = summary.workspace_root;
        } else {
            self.session_title = "Session".to_string();
            self.reasoning_effort = None;
            self.set_account(None);
        }
        let workspace_changed = !same_workspace(&prev_workspace, &self.workspace_root);
        if workspace_changed {
            self.workspace_info = None;
            self.trust_banner = None;
        }
        self.load_session_composer_draft(&session_id);
        self.active_session_id = Some(session_id);
        self.pending_draft_backend_sync = false;
        self.backend_before_change = None;
        self.model_report = None;
        self.reported_window = None;
        self.awaiting_session_create = false;
        self.session_switch_failed = false;
        self.awaiting_initial_workspace = false;
        self.checkout_mode = CheckoutMode::Local;
        self.active_worktree_id = None;
        self.active_worktree_path = None;
        self.active_worktree_branch = None;
        self.worktree_pending = false;
        self.pending_worktree_prompt = None;
        self.blocks.clear();
        self.block_seqs.clear();
        self.thinking_durations.clear();
        self.main_composer_dock
            .snap(crate::anim::ComposerDockMode::Launchpad);
        self.side_composer_docks.clear();
        self.clear_source_reveal();
        self.reset_turn_progress();
        self.streaming = false;
        self.turn_started_at = None;
        self.thinking_started_at = None;
        self.pending_approvals.clear();
        self.latest_verification = None;
        self.selected_approval = 0;
        self.permission_review_open = false;
        self.session_plan.clear();
        self.session_subagents.clear();
        self.turn_outcome = SessionTurnOutcome::Idle;
        self.focused_agent_id = None;
        self.context_gauge = ContextGauge::default();
        self.context_ring.reset();
        self.sync_context_window_for_active_model();
        self.right_pane.reset_session_views();
        self.settings.reset_for_session(workspace_changed);
        if let Some(cmd) = self
            .connections
            .invalidate_for_scope_change(self.active_session_id.clone())
        {
            self.pending_connection_commands.push(cmd);
        }
        self.last_seq = 0;
        self.replaying = true;
        self.turn_timing = None;
        self.status_message = None;
        self.last_checkpoint_failure = None;
        self.focused_message_action = None;
        self.copied_message = None;
        self.chat_scroll_state.pin_to_bottom();
        self.invalidate_changes();
        self.invalidate_pulls();
    }

    /// Index of the block whose reasoning is arriving now. Answering, a permission
    /// prompt, a stop request and the end of the turn all leave no live block.
    #[must_use]
    pub fn live_thinking_block(&self) -> Option<usize> {
        self.thinking_started_at?;
        if !self.streaming || self.is_cancelling() || !self.pending_approvals.is_empty() {
            return None;
        }
        self.blocks.iter().rposition(|block| {
            matches!(
                block,
                ChatBlock::Assistant {
                    streaming: true,
                    ..
                }
            )
        })
    }

    /// Start of the wait for a side chat answer, while that answer can still arrive.
    #[must_use]
    pub fn side_thinking_since(
        &self,
        side: &crate::right_pane::SideChatPanelState,
        question_seq: u64,
    ) -> Option<Instant> {
        let latest = side.entries.last()?;
        if self.disconnected.is_some()
            || latest.question_seq != question_seq
            || latest.answer.is_some()
        {
            return None;
        }
        side.asked_at
    }

    /// Returns the recorded elapsed seconds for the active streaming turn.
    #[must_use]
    pub fn active_elapsed_secs(&self, now: Instant) -> Option<u64> {
        if !self.streaming {
            return None;
        }
        let started = self.turn_started_at.or(self.thinking_started_at)?;
        Some(now.saturating_duration_since(started).as_secs())
    }

    /// Returns pull-request overview entries derived from the active session's linked PRs.
    #[must_use]
    pub fn activity_pull_overviews(&self) -> Vec<ActivityPullOverview> {
        use zeal_protocol::{PullChecksState, PullState};

        self.pulls
            .iter()
            .map(|rec| {
                let key_label = format!("{}/{}", rec.link.key.owner, rec.link.key.repo);
                let number = rec.link.key.number;
                let (title, status_label) = match rec.metadata.as_ref() {
                    Some(meta) => {
                        let state_text = match meta.state {
                            PullState::Draft => "Draft",
                            PullState::Open => "Open",
                            PullState::Merged => "Merged",
                            PullState::Closed => "Closed",
                        };
                        let ci_text = match meta.checks {
                            PullChecksState::Passed => " · CI passed",
                            PullChecksState::Failed => " · CI failed",
                            PullChecksState::Pending => " · CI pending",
                            PullChecksState::Unavailable => "",
                        };
                        let stale_text = if meta.stale { " · Stale" } else { "" };
                        let title = if meta.title.trim().is_empty() {
                            format!("Pull request #{number}")
                        } else {
                            crate::actions::sanitize_single_line(&meta.title)
                        };
                        (title, format!("{state_text}{ci_text}{stale_text}"))
                    }
                    None => (format!("Pull request #{number}"), "Unverified".to_string()),
                };
                ActivityPullOverview {
                    key: rec.link.key.clone(),
                    key_label,
                    number,
                    title,
                    status_label,
                    url: rec.link.key.canonical_url(),
                }
            })
            .collect()
    }

    /// Computes the highest-priority session status for the Activity trigger
    /// and header: approvals and failures always outrank running, interrupted, cancelled, and idle states.
    #[must_use]
    pub fn activity_status(&self) -> (ActivityStatusKind, String) {
        if !self.pending_approvals.is_empty() {
            let count = self.pending_approvals.len();
            let label = if count == 1 {
                "Waiting for approval".to_string()
            } else {
                format!("{count} approvals waiting")
            };
            return (ActivityStatusKind::WaitingApproval, label);
        }
        if self
            .linked_session_task()
            .is_some_and(|t| t.status == TaskStatus::Parked)
        {
            return (
                ActivityStatusKind::WaitingApproval,
                "Waiting for approval".to_string(),
            );
        }
        if let Some(ref verif) = self.latest_verification
            && verif.failed
        {
            return (
                ActivityStatusKind::Failed,
                format!("Failed: {}", verif.label),
            );
        }
        if matches!(self.turn_outcome, SessionTurnOutcome::Failed { .. }) {
            return (ActivityStatusKind::Failed, "Turn failed".to_string());
        }
        if let Some(active) = self.active_session_id.as_deref() {
            let failed_agent = self
                .session_subagents
                .iter()
                .chain(
                    self.left_pane
                        .subagents
                        .iter()
                        .filter(|a| a.session_id == active),
                )
                .any(|a| a.status == zeal_protocol::SubagentStatus::Failed);
            if failed_agent {
                return (ActivityStatusKind::Failed, "Subagent failed".to_string());
            }
            let failed_task =
                self.left_pane.tasks.iter().any(|t| {
                    t.session_id.as_deref() == Some(active) && t.status == TaskStatus::Failed
                });
            if failed_task {
                return (ActivityStatusKind::Failed, "Task failed".to_string());
            }
        }
        if !self.streaming
            && let Some(ChatBlock::ToolGroup(group)) = self.blocks.last()
            && group.has_error()
        {
            return (ActivityStatusKind::Failed, "Tool call failed".to_string());
        }
        let any_running_agent = self.session_subagents.iter().any(|a| a.status.is_running());
        let running_task = self
            .linked_session_task()
            .is_some_and(|t| t.status == TaskStatus::Running);
        if self.streaming || any_running_agent || running_task {
            return (ActivityStatusKind::Working, "Working".to_string());
        }
        if matches!(self.turn_outcome, SessionTurnOutcome::Interrupted) {
            return (ActivityStatusKind::Interrupted, "Interrupted".to_string());
        }
        if matches!(self.turn_outcome, SessionTurnOutcome::Cancelled)
            || self
                .linked_session_task()
                .is_some_and(|t| t.status == TaskStatus::Cancelled)
        {
            return (ActivityStatusKind::Cancelled, "Cancelled".to_string());
        }
        (ActivityStatusKind::Idle, "Idle".to_string())
    }

    /// Accessible label for the fixed title-bar Activity trigger, including
    /// the current status and recorded elapsed time when active.
    #[must_use]
    pub fn activity_trigger_label(&self) -> String {
        self.activity_trigger_label_at(Instant::now())
    }

    /// Deterministic variant of [`Self::activity_trigger_label`] for tests.
    #[must_use]
    pub fn activity_trigger_label_at(&self, now: Instant) -> String {
        let (_kind, status_label) = self.activity_status();
        let status_clean = crate::actions::sanitize_single_line(&status_label);
        match self.active_elapsed_secs(now) {
            Some(secs) => format!("Activity · {status_clean} · {}", format_elapsed(secs)),
            None => format!("Activity · {status_clean}"),
        }
    }

    /// Returns `true` when `session_id` has a live (non-exited) terminal shell.
    #[must_use]
    pub fn has_running_terminal_for_session(&self, session_id: &str) -> bool {
        let running_tab = self
            .right_pane
            .tab_entries
            .iter()
            .filter(|e| e.kind == RightPaneTab::Terminal)
            .any(|e| {
                let key = crate::right_pane::RightPaneState::terminal_key_for_entry(session_id, *e);
                self.right_pane
                    .terminal_for_session(&key)
                    .is_some_and(|s| !s.is_exited())
            });
        running_tab
            || self
                .right_pane
                .terminal_for_session(session_id)
                .is_some_and(|s| !s.is_exited())
    }

    /// Projects the active session's typed overview rows for the Activity popover.
    /// Absent or empty sections are hidden, except `LinkPr` which is always offered
    /// when a session is active.
    #[must_use]
    pub fn activity_rows(&self) -> Vec<ActivityRow> {
        self.activity_rows_at(Instant::now())
    }

    /// Same as [`Self::activity_rows`], accepting an explicit `now` for deterministic tests.
    #[must_use]
    pub fn activity_rows_at(&self, now: Instant) -> Vec<ActivityRow> {
        let Some(active_sid) = self.active_session_id.as_deref() else {
            return Vec::new();
        };
        let mut rows = Vec::new();

        let (kind, status_label) = self.activity_status();
        rows.push(ActivityRow::Status {
            kind,
            label: status_label,
            elapsed_secs: self.active_elapsed_secs(now),
        });

        let checkout_identity = self.right_pane.active_diffs().checkout.as_ref();
        let checkout_path = checkout_identity
            .and_then(|c| c.path.as_deref())
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| self.execution_directory());
        if !checkout_path.trim().is_empty() {
            let project_name = self
                .workspace_info
                .as_ref()
                .map(WorkspaceInfoState::repo_name)
                .unwrap_or_else(|| {
                    std::path::Path::new(&self.workspace_root)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| checkout_path.to_string())
                });
            let branch = checkout_identity
                .and_then(|c| c.branch.clone())
                .or_else(|| self.active_worktree_branch.clone())
                .or_else(|| {
                    self.workspace_info
                        .as_ref()
                        .and_then(|info| info.git_branch.clone())
                });
            let mode = checkout_identity
                .map(|c| c.mode)
                .unwrap_or(self.checkout_mode);
            let mode_label = match mode {
                CheckoutMode::Local => "Local".to_string(),
                CheckoutMode::Worktree => "Worktree".to_string(),
            };
            rows.push(ActivityRow::Checkout {
                project_name,
                branch,
                mode_label,
                path: checkout_path.to_string(),
            });
        }

        if let Some((file_count, added_lines, removed_lines)) =
            self.right_pane.active_diffs().net_change_totals()
        {
            let index_only_count = self.right_pane.active_diffs().index_only_count();
            if file_count > 0 || index_only_count > 0 {
                rows.push(ActivityRow::Changes {
                    file_count,
                    added_lines,
                    removed_lines,
                    index_only_count,
                });
            }
        }

        if self.has_workspace() {
            rows.push(ActivityRow::Terminal {
                running: self.has_running_terminal_for_session(active_sid),
            });
        }

        for pr in self.activity_pull_overviews() {
            rows.push(ActivityRow::PullRequest(pr));
        }
        rows.push(ActivityRow::LinkPr);

        if !self.session_plan.is_empty() {
            let c = self.session_plan.counts();
            rows.push(ActivityRow::Plan {
                completed: c.completed,
                total: c.total,
                failed: c.failed,
                active_step: self
                    .session_plan
                    .active_step_label()
                    .map(|s| first_line_preview(s, 48)),
            });
        }

        let mut session_agents: Vec<&zeal_protocol::SubagentSummary> =
            if !self.session_subagents.is_empty() {
                self.session_subagents.iter().collect()
            } else {
                self.left_pane
                    .subagents
                    .iter()
                    .filter(|a| a.session_id == active_sid)
                    .collect()
            };
        session_agents.sort_by_key(|a| {
            let priority = match a.status {
                zeal_protocol::SubagentStatus::Failed => 0,
                zeal_protocol::SubagentStatus::Running => 1,
                zeal_protocol::SubagentStatus::Cancelled => 2,
                zeal_protocol::SubagentStatus::Completed => 3,
            };
            (priority, a.created_at, a.agent_id.as_str())
        });
        for agent in session_agents {
            let label = if !agent.prompt.trim().is_empty() {
                first_line_preview(&agent.prompt, 48)
            } else {
                agent
                    .branch
                    .as_deref()
                    .filter(|b| !b.is_empty())
                    .unwrap_or(agent.agent_id.as_str())
                    .to_string()
            };
            rows.push(ActivityRow::Subagent {
                agent_id: agent.agent_id.clone(),
                session_id: agent.session_id.clone(),
                label,
                backend: backend_display_label(agent.backend, agent.acp_agent.as_deref()),
                status: agent.status,
                can_cancel: agent.status.is_running(),
            });
        }

        let mut visible_tasks: Vec<&zeal_protocol::TaskSummary> = self
            .left_pane
            .tasks
            .iter()
            .filter(|t| {
                t.session_id.as_deref() == Some(active_sid)
                    || matches!(
                        t.status,
                        TaskStatus::Parked | TaskStatus::Failed | TaskStatus::Running
                    )
            })
            .collect();
        visible_tasks.sort_by_key(|t| {
            let rank = match t.status {
                TaskStatus::Parked => 0,
                TaskStatus::Failed => 1,
                TaskStatus::Running => 2,
                TaskStatus::Queued => 3,
                TaskStatus::Cancelled => 4,
                TaskStatus::Done => 5,
            };
            (rank, std::cmp::Reverse(t.created_at))
        });
        for task in visible_tasks.into_iter().take(4) {
            let backend = task
                .backend
                .map(|b| backend_display_label(b, task.acp_agent.as_deref()))
                .unwrap_or_else(|| "auto".to_string());
            rows.push(ActivityRow::BackgroundTask {
                task_id: task.id.clone(),
                session_id: task.session_id.clone(),
                label: first_line_preview(&task.prompt, 44),
                backend,
                status: task.status,
                error: task.error.clone(),
                can_cancel: matches!(
                    task.status,
                    TaskStatus::Queued | TaskStatus::Running | TaskStatus::Parked
                ),
            });
        }

        let session_tasks: Vec<&zeal_protocol::TaskSummary> = self
            .left_pane
            .tasks
            .iter()
            .filter(|t| t.session_id.as_deref() == Some(active_sid))
            .collect();
        if !session_tasks.is_empty() {
            let completed = session_tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Done)
                .count();
            let failed = session_tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Failed)
                .count();
            rows.push(ActivityRow::Tasks {
                completed,
                total: session_tasks.len(),
                failed,
            });
        }

        if let Some(ref verif) = self.latest_verification {
            rows.push(ActivityRow::Verification {
                label: verif.label.clone(),
                detail: verif.detail.clone(),
                failed: verif.failed,
            });
        }

        let total_tokens = self
            .context_gauge
            .input_tokens
            .saturating_add(self.context_gauge.output_tokens);
        let context_percent =
            (total_tokens > 0 && self.context_gauge.window_tokens > 0).then(|| {
                (self.context_gauge.fill_fraction() * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u8
            });
        let estimated_cost_label = (self.context_gauge.cost_micros > 0).then(|| {
            let dollars = (self.context_gauge.cost_micros as f64) / 1_000_000.0;
            if self.context_gauge.cost_micros < 10_000 {
                format!("Est. cost ${dollars:.4}")
            } else {
                format!("Est. cost ${dollars:.2}")
            }
        });
        let tokens_summary =
            (total_tokens > 0).then(|| format!("{} tokens", format_token_count(total_tokens)));
        if context_percent.is_some() || estimated_cost_label.is_some() || tokens_summary.is_some() {
            rows.push(ActivityRow::ContextAndUsage {
                context_percent,
                estimated_cost_label,
                tokens_summary,
            });
        }

        rows
    }

    /// Opens and expands Activity, focusing the panel and requesting a coalesced
    /// checkout summary refresh.
    pub fn open_activity(&mut self) -> Option<ClientCommand> {
        self.activity.open_panel();
        self.input_focus = InputFocus::ActivityPanel;
        self.request_summary_refresh()
    }

    /// Toggles Activity via the top-right trigger and manages focus cleanly.
    pub fn toggle_activity(&mut self) -> Option<ClientCommand> {
        let was_expanded = self.activity.is_expanded();
        self.activity.toggle();
        if self.activity.is_expanded() {
            let _ = self.dismiss_tool_chooser(false);
            self.input_focus = InputFocus::ActivityPanel;
            self.request_summary_refresh()
        } else {
            if was_expanded && self.input_focus == InputFocus::ActivityPanel {
                self.input_focus = InputFocus::ActivityTrigger;
            }
            None
        }
    }

    /// Toggles Activity pin state without losing focus or right-pane tabs.
    pub fn toggle_activity_pin(&mut self) {
        self.activity.toggle_pin();
    }

    /// Collapses Activity while retaining its `pinned` state and moves focus to the trigger.
    pub fn collapse_activity(&mut self) {
        self.activity.collapse();
        if self.input_focus == InputFocus::ActivityPanel {
            self.input_focus = InputFocus::ActivityTrigger;
        }
    }

    /// Explicitly closes Activity, clears `pinned`, and restores focus to the trigger.
    pub fn close_activity(&mut self) {
        self.activity.close();
        if self.input_focus == InputFocus::ActivityPanel {
            self.input_focus = InputFocus::ActivityTrigger;
        }
    }

    /// Dismisses a transient (unpinned) Activity panel without cancelling a turn,
    /// eating composer drafts, or stealing focus already moved by an outside click.
    pub fn dismiss_transient_activity(&mut self) -> bool {
        if self.activity.is_expanded() && !self.activity.pinned {
            self.activity.close();
            if self.input_focus == InputFocus::ActivityPanel {
                self.input_focus = InputFocus::ActivityTrigger;
            }
            true
        } else {
            false
        }
    }

    /// Handles `Escape` with Activity precedence before any global cancel shortcut.
    ///
    /// - Transient (unpinned) expanded panel: closes Activity and focuses trigger.
    /// - Pinned expanded panel with focus inside it: keeps panel open and focuses trigger.
    /// - Otherwise returns `false`.
    pub fn handle_activity_escape(&mut self) -> bool {
        if self.activity.is_expanded() && !self.activity.pinned {
            self.activity.close();
            self.input_focus = InputFocus::ActivityTrigger;
            return true;
        }
        if self.activity.is_expanded() && self.input_focus == InputFocus::ActivityPanel {
            self.input_focus = InputFocus::ActivityTrigger;
            return true;
        }
        false
    }

    /// Closes Activity, expands the right pane if needed, focuses an existing
    /// terminal (or opens one), moves focus to the terminal, and emits a
    /// `StartTerminal` command only when no shell screen exists yet for that
    /// terminal key.
    pub fn open_terminal_from_activity(
        &mut self,
        term_rows: u16,
        term_cols: u16,
    ) -> Option<ClientCommand> {
        self.close_activity();
        let _ = self.dismiss_tool_chooser(false);
        if self.pull_review.is_some() && !self.close_pull_review() {
            return None;
        }
        if !self.has_workspace() {
            return None;
        }
        self.right_pane_open = true;
        self.saved_panes_before_focus = None;
        self.right_pane.open_tab(RightPaneTab::Terminal);
        self.input_focus = InputFocus::Terminal;
        crate::actions::commands_for_right_tab(self, RightPaneTab::Terminal, term_rows, term_cols)
            .into_iter()
            .next()
    }

    /// Applies a row/header [`ActivityAction`] while preserving composer drafts and
    /// unrelated right-pane tabs.
    pub fn apply_activity_action(&mut self, action: ActivityAction) -> Option<ClientCommand> {
        match action {
            ActivityAction::OpenReview => {
                self.right_pane_open = true;
                self.saved_panes_before_focus = None;
                self.right_pane.open_tab(RightPaneTab::Diffs);
                let diffs = self.right_pane.active_diffs_mut();
                diffs.branch.choose_mode(false);
                self.request_summary_refresh()
            }
            ActivityAction::OpenTerminal => self.open_terminal_from_activity(24, 80),
            ActivityAction::OpenPull(_url) => {
                // External URL launch is executed by the GPUI shell in `dispatch_activity_action`.
                None
            }
            ActivityAction::ReviewPull(key) => {
                if !self.activity.pinned {
                    self.activity.open = false;
                    self.activity.collapsed = false;
                }
                self.open_pull_review(key).into_iter().next()
            }
            ActivityAction::LinkPull => {
                if !self.activity.pinned {
                    self.activity.open = false;
                    self.activity.collapsed = false;
                }
                self.open_link_pr();
                self.request_summary_refresh()
            }
            ActivityAction::TogglePlan => {
                self.toggle_session_plan();
                None
            }
            ActivityAction::FocusAgent(agent_id) => {
                if self.active_session_subagent(&agent_id).is_some() {
                    self.open_agent_detail(&agent_id);
                    if !self.activity.pinned {
                        self.activity.open = false;
                        self.activity.collapsed = false;
                    }
                } else if let Some(target_sid) = self
                    .left_pane
                    .subagents
                    .iter()
                    .find(|a| a.agent_id == agent_id)
                    .map(|a| a.session_id.clone())
                {
                    self.select_session(target_sid);
                    self.focused_agent_id = Some(agent_id);
                    if !self.activity.pinned {
                        self.activity.open = false;
                        self.activity.collapsed = false;
                    }
                } else if self.sessions.iter().any(|s| s.session_id == agent_id) {
                    self.select_session(agent_id);
                    if !self.activity.pinned {
                        self.activity.open = false;
                        self.activity.collapsed = false;
                    }
                } else {
                    self.left_pane_open = true;
                    self.saved_panes_before_focus = None;
                    self.status_message = Some(format!("Subagent: {agent_id}"));
                }
                None
            }
            ActivityAction::CancelAgent {
                session_id,
                agent_id,
            } => Some(ClientCommand::CancelAgent {
                session_id,
                agent_id,
            }),
            ActivityAction::OpenTaskSession(session_id) => {
                self.select_session(session_id);
                if !self.activity.pinned {
                    self.activity.open = false;
                    self.activity.collapsed = false;
                }
                None
            }
            ActivityAction::CancelTask(task_id) => Some(ClientCommand::CancelTask { task_id }),
            ActivityAction::Refresh => self.request_summary_refresh(),
        }
    }

    /// Returns the background task linked to the currently active session, if any.
    #[must_use]
    pub fn linked_session_task(&self) -> Option<&zeal_protocol::TaskSummary> {
        let active = self.active_session_id.as_deref()?;
        self.left_pane
            .tasks
            .iter()
            .find(|t| t.session_id.as_deref() == Some(active))
    }

    /// Looks up a delegated subagent belonging to the active session.
    #[must_use]
    pub fn active_session_subagent(
        &self,
        agent_id: &str,
    ) -> Option<&zeal_protocol::SubagentSummary> {
        if let Some(found) = self
            .session_subagents
            .iter()
            .find(|a| a.agent_id == agent_id)
        {
            return Some(found);
        }
        let active = self.active_session_id.as_deref()?;
        self.left_pane
            .subagents
            .iter()
            .find(|a| a.session_id == active && a.agent_id == agent_id)
    }

    /// Toggles expansion of the docked structured plan strip.
    pub fn toggle_session_plan(&mut self) {
        if !self.session_plan.is_empty() {
            self.session_plan.expanded = !self.session_plan.expanded;
        }
    }

    /// Toggles expansion of an inline [`ChatBlock::SubagentCard`].
    pub fn toggle_subagent_card(&mut self, agent_id: &str) {
        for block in &mut self.blocks {
            if let ChatBlock::SubagentCard {
                agent_id: id,
                expanded,
            } = block
                && id == agent_id
            {
                *expanded = !*expanded;
                return;
            }
        }
    }

    /// Ensures a deduplicated inline [`ChatBlock::SubagentCard`] exists for `agent_id`
    /// and expands it for inspection.
    pub fn open_agent_detail(&mut self, agent_id: &str) {
        self.focused_agent_id = Some(agent_id.to_string());
        for block in &mut self.blocks {
            if let ChatBlock::SubagentCard {
                agent_id: id,
                expanded,
            } = block
                && id == agent_id
            {
                *expanded = true;
                return;
            }
        }
        self.blocks.push(ChatBlock::SubagentCard {
            agent_id: agent_id.to_string(),
            expanded: true,
        });
    }

    fn upsert_session_subagent(&mut self, agent: zeal_protocol::SubagentSummary) {
        let should_expand = agent.status == zeal_protocol::SubagentStatus::Failed
            || self.focused_agent_id.as_deref() == Some(agent.agent_id.as_str());
        let agent_id = agent.agent_id.clone();
        if let Some(existing) = self
            .session_subagents
            .iter_mut()
            .find(|a| a.agent_id == agent.agent_id)
        {
            *existing = agent;
        } else {
            self.session_subagents.push(agent);
        }
        if let Some(ChatBlock::SubagentCard { expanded, .. }) = self
            .blocks
            .iter_mut()
            .find(|b| matches!(b, ChatBlock::SubagentCard { agent_id: id, .. } if id == &agent_id))
        {
            if should_expand {
                *expanded = true;
            }
        } else {
            self.blocks.push(ChatBlock::SubagentCard {
                agent_id,
                expanded: should_expand,
            });
        }
    }

    /// Toggles the disclosure state of the tool activity group at `block_index`.
    pub fn toggle_tool_group(&mut self, block_index: usize) {
        if let Some(ChatBlock::ToolGroup(group)) = self.blocks.get_mut(block_index) {
            group.expanded = !group.expanded;
            if group.expanded
                && let [item] = group.items.as_mut_slice()
                && item.kind == ToolRowKind::Run
            {
                item.expanded = true;
            }
            group.user_expanded = Some(group.expanded);
        }
    }

    /// Toggles the disclosure state of visible reasoning text for the assistant
    /// block at `block_index`. No-op when reasoning text is empty or whitespace-only.
    pub fn toggle_thinking(&mut self, block_index: usize) {
        if let Some(ChatBlock::Assistant {
            thinking,
            thinking_expanded,
            ..
        }) = self.blocks.get_mut(block_index)
            && !thinking.trim().is_empty()
        {
            *thinking_expanded = !*thinking_expanded;
        }
    }

    /// Toggles the disclosure state of the latest assistant block that contains
    /// visible reasoning text. Returns `true` if a block was toggled.
    pub fn toggle_latest_thinking(&mut self) -> bool {
        let Some(idx) = self.blocks.iter().rposition(
            |b| matches!(b, ChatBlock::Assistant { thinking, .. } if !thinking.trim().is_empty()),
        ) else {
            return false;
        };
        // Reasoning behind a closed row comes into view open.
        if !self.reveal_work(idx)
            || matches!(
                self.blocks.get(idx),
                Some(ChatBlock::Assistant {
                    thinking_expanded: false,
                    ..
                })
            )
        {
            self.toggle_thinking(idx);
        }
        true
    }

    /// The work each completed turn puts behind its row. Running, stopped and failed
    /// turns keep everything in view, as do failed, denied and cancelled calls,
    /// unfinished subagents and notices.
    #[must_use]
    pub fn work_folds(&self) -> Vec<WorkFold> {
        let mut folds = Vec::new();
        let mut start = 0;
        for (idx, block) in self.blocks.iter().enumerate() {
            let turn = match block {
                ChatBlock::TurnSummary(turn) => turn,
                ChatBlock::Recovery(_) => {
                    start = idx + 1;
                    continue;
                }
                _ => continue,
            };
            let first = std::mem::replace(&mut start, idx + 1);
            if turn.summary.outcome != zeal_protocol::TurnOutcome::Completed {
                continue;
            }
            // A queued message can start the next turn's range inside this one.
            let in_turn = |i: &usize| {
                self.block_seqs
                    .get(*i)
                    .is_some_and(|&seq| seq > turn.summary.turn_seq)
            };
            let Some(answer) = (first..idx).filter(in_turn).rev().find(|&i| {
                matches!(
                    &self.blocks[i],
                    ChatBlock::Assistant {
                        markdown,
                        streaming: false,
                        ..
                    } if !markdown.trim().is_empty()
                )
            }) else {
                continue;
            };
            let blocks: Vec<usize> = (first..answer)
                .filter(in_turn)
                .filter(|&i| match &self.blocks[i] {
                    ChatBlock::Assistant {
                        thinking, markdown, ..
                    } => !thinking.trim().is_empty() || !markdown.trim().is_empty(),
                    ChatBlock::ToolGroup(group) => group
                        .items
                        .iter()
                        .all(|item| item.status == zeal_protocol::ToolCallStatus::Completed),
                    ChatBlock::SubagentCard { agent_id, .. } => {
                        self.active_session_subagent(agent_id).is_some_and(|agent| {
                            agent.status == zeal_protocol::SubagentStatus::Completed
                        })
                    }
                    _ => false,
                })
                .collect();
            if !blocks.is_empty() {
                folds.push(WorkFold {
                    summary: idx,
                    blocks,
                    answer,
                    expanded: turn.work_expanded,
                });
            }
        }
        folds
    }

    /// Opens or closes the "Worked for" row of the turn summary at `summary_index`.
    pub fn toggle_work(&mut self, summary_index: usize) {
        if let Some(ChatBlock::TurnSummary(block)) = self.blocks.get_mut(summary_index) {
            block.work_expanded = !block.work_expanded;
            if block.work_expanded {
                // The row stays where it was clicked and the work opens below it.
                self.chat_scroll_state.pinned_to_bottom = false;
            }
        }
    }

    /// Opens the closed row that hides `block_index` or its reasoning.
    /// Returns `true` if there was one.
    pub fn reveal_work(&mut self, block_index: usize) -> bool {
        let reasoning = matches!(
            self.blocks.get(block_index),
            Some(ChatBlock::Assistant { thinking, .. }) if !thinking.trim().is_empty()
        );
        let Some(fold) = self.work_folds().into_iter().find(|fold| {
            !fold.expanded
                && (fold.blocks.contains(&block_index) || reasoning && fold.answer == block_index)
        }) else {
            return false;
        };
        self.toggle_work(fold.summary);
        true
    }

    /// Toggles the disclosure state of the turn summary block at `block_index`.
    pub fn toggle_turn_summary(&mut self, block_index: usize) {
        if let Some(ChatBlock::TurnSummary(block)) = self.blocks.get_mut(block_index) {
            block.expanded = !block.expanded;
        }
    }

    /// Toggles the expanded detail state of an individual tool call.
    pub fn toggle_tool_item(&mut self, block_index: usize, item_index: usize) {
        if let Some(ChatBlock::ToolGroup(group)) = self.blocks.get_mut(block_index)
            && let Some(item) = group.items.get_mut(item_index)
        {
            item.expanded = !item.expanded;
        }
    }

    /// Opens the tool group and expands a specific call (e.g. from an inline error callout).
    pub fn open_tool_item(&mut self, block_index: usize, item_index: usize) {
        if let Some(ChatBlock::ToolGroup(group)) = self.blocks.get_mut(block_index) {
            group.expanded = true;
            group.user_expanded = Some(true);
            if let Some(item) = group.items.get_mut(item_index) {
                item.expanded = true;
            }
        }
    }

    /// Toggles an exploration sub-cluster inside an expanded tool group.
    pub fn toggle_exploration_cluster(&mut self, block_index: usize, cluster_start: usize) {
        if let Some(ChatBlock::ToolGroup(group)) = self.blocks.get_mut(block_index)
            && !group.expanded_exploration_clusters.remove(&cluster_start)
        {
            group.expanded_exploration_clusters.insert(cluster_start);
        }
    }

    /// Reveals additional buffered output lines locally, or requests the next retained
    /// page from the daemon via `ClientCommand::GetToolCallOutput`.
    pub fn show_more_tool_output(
        &mut self,
        block_index: usize,
        item_index: usize,
    ) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        let ChatBlock::ToolGroup(group) = self.blocks.get_mut(block_index)? else {
            return None;
        };
        let item = group.items.get_mut(item_index)?;
        if item.output_line_count() > item.inline_lines_shown {
            item.inline_lines_shown = item
                .inline_lines_shown
                .saturating_add(SHOW_MORE_TOOL_LINES_STEP);
            return None;
        }
        if item.has_more_output && !item.loading_more {
            item.loading_more = true;
            return Some(ClientCommand::GetToolCallOutput {
                session_id,
                call_id: item.call_id.clone(),
                offset_bytes: item.output.len() as u64,
                max_bytes: 0,
            });
        }
        None
    }

    /// Toggles the left sidebar pane state.
    pub fn toggle_left_pane(&mut self) {
        self.left_pane_open = !self.left_pane_open;
        if self.left_pane_open {
            self.saved_panes_before_focus = None;
        }
    }

    /// Returns `true` if `focus` can still validly receive keyboard input right now.
    fn is_input_focus_valid(&self, focus: InputFocus) -> bool {
        let shows = |tab| self.right_pane_open && self.right_pane.is_showing_tab(tab);
        match focus {
            InputFocus::Composer | InputFocus::ActivityTrigger => true,
            InputFocus::Conversation => self.can_focus_conversation(),
            InputFocus::SideChatInput => shows(RightPaneTab::SideChat),
            InputFocus::Terminal => shows(RightPaneTab::Terminal),
            InputFocus::BrowserAddress => shows(RightPaneTab::Browser),
            InputFocus::BrowserPage => {
                shows(RightPaneTab::Browser)
                    && self.right_pane.browser.sub_tab == BrowserSubTab::Page
            }
            InputFocus::Search => self.search_open,
            InputFocus::ThreadFilter => self.left_pane_open,
            InputFocus::ThreadRename => {
                (self.left_pane_open || self.titlebar_renaming)
                    && self.left_pane.renaming_session_id.is_some()
            }
            InputFocus::ProjectRename => {
                self.left_pane_open && self.left_pane.renaming_project_workspace.is_some()
            }
            InputFocus::LinkPrInput => self.link_pr_visible(),
            InputFocus::ActivityPanel => self.activity.is_expanded(),
            InputFocus::PullReview => self.pull_review.is_some(),
            InputFocus::MessageAction => {
                !self.is_launchpad()
                    && self
                        .focused_message_action
                        .is_some_and(|f| self.is_message_action_valid(f))
            }
        }
    }

    /// Opens the compact right-pane tool chooser anchored to `anchor`, saving
    /// the current focus so cancelling returns to the user's prior target.
    pub fn open_tool_chooser(&mut self, anchor: crate::right_pane::ToolChooserAnchor) {
        self.tool_chooser_return_focus
            .get_or_insert(self.input_focus);
        self.autonomy_menu_open = false;
        self.model_menu_open = false;
        self.model_search_query.clear();
        let _ = self.close_message_menu();
        let _ = self.dismiss_transient_activity();
        self.right_pane.open_tool_chooser(anchor);
    }

    /// Closes the right-pane tool chooser, optionally restoring the prior focus
    /// target if it is still valid.
    pub fn dismiss_tool_chooser(&mut self, restore_focus: bool) -> bool {
        let was_open = self.right_pane.close_tool_chooser();
        let saved = self.tool_chooser_return_focus.take();
        if was_open && restore_focus {
            self.input_focus = saved
                .filter(|&f| self.is_input_focus_valid(f))
                .unwrap_or(InputFocus::Composer);
        }
        was_open
    }

    /// Chooses `tab` from the right-pane tool chooser, opening the right pane
    /// directly into that tool (or adding a new tab when opened from `+`).
    pub fn select_tool_from_chooser(
        &mut self,
        tab: RightPaneTab,
    ) -> Option<crate::right_pane::ToolChooserAnchor> {
        let anchor = self.right_pane.tool_chooser.anchor;
        let _ = self.right_pane.close_tool_chooser();
        self.tool_chooser_return_focus = None;
        self.right_pane_open = true;
        self.saved_panes_before_focus = None;
        if anchor == Some(crate::right_pane::ToolChooserAnchor::RightPanePlusButton) {
            self.right_pane.open_new_tab(tab);
        } else {
            self.right_pane.open_tab(tab);
        }
        match tab {
            RightPaneTab::Terminal => self.input_focus = InputFocus::Terminal,
            RightPaneTab::SideChat => self.input_focus = InputFocus::SideChatInput,
            RightPaneTab::Browser => {
                if self.input_focus.is_in_right_pane()
                    && !matches!(
                        self.input_focus,
                        InputFocus::BrowserAddress | InputFocus::BrowserPage
                    )
                {
                    self.input_focus = InputFocus::Composer;
                }
            }
            _ => {
                if self.input_focus.is_in_right_pane() {
                    self.input_focus = InputFocus::Composer;
                }
            }
        }
        anchor
    }

    /// Toggles the right inspector pane state. When closed with no restorable
    /// tool content, toggles the compact tool chooser instead of expanding an
    /// empty inspector pane.
    pub fn toggle_right_pane(&mut self) {
        if self.right_pane_open {
            self.right_pane_open = false;
            let _ = self.dismiss_tool_chooser(false);
            if self.input_focus.is_in_right_pane() {
                self.input_focus = InputFocus::Composer;
            }
        } else if self.right_pane.has_restorable_content() || self.active_review().is_some() {
            let _ = self.dismiss_tool_chooser(false);
            self.right_pane.launcher_open = false;
            self.right_pane_open = true;
            self.saved_panes_before_focus = None;
        } else if self.right_pane.tool_chooser.open
            && self.right_pane.tool_chooser.anchor
                == Some(crate::right_pane::ToolChooserAnchor::TitlebarButton)
        {
            let _ = self.dismiss_tool_chooser(true);
        } else {
            self.open_tool_chooser(crate::right_pane::ToolChooserAnchor::TitlebarButton);
        }
    }

    /// Returns `true` when both Left and Right panes are collapsed.
    #[must_use]
    pub const fn is_focus_mode(&self) -> bool {
        !self.left_pane_open && !self.right_pane_open
    }

    /// Collapses both panes into Focus Mode (remembering which panes were open),
    /// or restores the previously open panes when already in Focus Mode.
    pub fn toggle_focus_mode(&mut self) {
        if self.left_pane_open || self.right_pane_open {
            let _ = self.dismiss_tool_chooser(false);
            self.saved_panes_before_focus = Some((self.left_pane_open, self.right_pane_open));
            self.left_pane_open = false;
            self.right_pane_open = false;
            if self.input_focus.is_in_right_pane() {
                self.input_focus = InputFocus::Composer;
            }
        } else {
            let _ = self.dismiss_tool_chooser(false);
            let (left, right) = self.saved_panes_before_focus.take().unwrap_or((true, true));
            let restore_right = right
                && (self.right_pane.has_restorable_content() || self.active_review().is_some());
            if !left && !restore_right {
                self.left_pane_open = true;
            } else {
                self.left_pane_open = left;
                self.right_pane_open = restore_right;
            }
        }
    }

    /// Opens an in-window confirmation prompt unless a mutating action is already in flight.
    pub fn request_confirmation(&mut self, confirmation: PendingConfirmation) {
        if !self.action_in_flight() {
            self.pending_confirmation = Some(confirmation);
        }
    }

    /// Dismisses any open in-window confirmation prompt.
    pub fn cancel_confirmation(&mut self) {
        self.pending_confirmation = None;
    }

    /// Whether the result of a confirmed action is still to come.
    #[must_use]
    pub const fn action_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Confirms the pending action, and returns its commands. An action that changes files
    /// blocks others until its result arrives, so it cannot be triggered twice.
    pub fn confirm_pending_action(&mut self) -> Vec<ClientCommand> {
        if self.action_in_flight() {
            return Vec::new();
        }
        let Some(confirmed) = self.pending_confirmation.take() else {
            return Vec::new();
        };
        if confirmed.reports_completion() {
            self.in_flight = Some(confirmed.clone());
        }
        match &confirmed {
            PendingConfirmation::CloseTerminal { session_id } => {
                if let Some(screen) = self.right_pane.terminal_for_session_mut(session_id) {
                    screen.set_exited(None);
                }
            }
            PendingConfirmation::CloseRunningSideChat { tab_id, .. } => {
                self.right_pane.close_tab_id(*tab_id);
                if self.right_pane.tab_entries.is_empty() && self.active_review().is_none() {
                    self.right_pane_open = false;
                    let _ = self.right_pane.close_tool_chooser();
                    self.tool_chooser_return_focus = None;
                    if self.input_focus.is_in_right_pane() {
                        self.input_focus = InputFocus::Composer;
                    }
                }
            }
            PendingConfirmation::DiscardSettingsChanges
            | PendingConfirmation::CloseWindowWithUnsavedSettings => {
                self.close_settings_force();
            }
            PendingConfirmation::DeleteProviderApiKey { .. } => {
                self.settings.saving_api_key = true;
            }
            PendingConfirmation::DisableProvider { provider, .. } => {
                return self
                    .settings
                    .build_set_provider_enabled_command(provider, false)
                    .into_iter()
                    .collect();
            }
            PendingConfirmation::CleanupOrphanWorktrees { .. } => {
                self.settings.cleaning_worktrees = true;
            }
            PendingConfirmation::RemoveAccount { backend, name } => {
                return self
                    .settings
                    .build_remove_account_command(*backend, name)
                    .into_iter()
                    .collect();
            }
            PendingConfirmation::EnableAutoMode { .. } => {
                self.auto_mode_acknowledged = true;
                self.autonomy_mode = AutonomyMode::AutoWorkspace;
                let mut cmds = confirmed.into_commands();
                if let Some(save_cmd) = self.settings.build_set_config_value_command(
                    "permissions",
                    "auto_mode_acknowledged",
                    "true",
                ) {
                    cmds.push(save_cmd);
                }
                return cmds;
            }
            PendingConfirmation::RelocateProject { from, to, .. } => {
                self.left_pane.move_project(from, to);
            }
            PendingConfirmation::DeleteProject {
                workspace_root,
                session_ids,
                ..
            } => {
                self.left_pane.forget_project(workspace_root);
                for session_id in session_ids {
                    self.discard_session_draft(session_id);
                    self.forget_branch_picker_session(session_id);
                }
                self.forget_branch_picker_workspace(workspace_root);
                if let Some(active_id) = self.active_session_id.as_deref()
                    && session_ids.iter().any(|id| id == active_id)
                {
                    self.active_session_id = None;
                }
            }
            _ => {}
        }
        confirmed.into_commands()
    }

    fn apply_browser_event(&mut self, event: &ServerEvent) {
        self.right_pane.browser.apply(event);
    }

    /// The session whose page is visible in the Browser tab.
    #[must_use]
    pub fn visible_browser_session(&self) -> Option<&str> {
        let visible = self.disconnected.is_none()
            && self.right_pane_open
            && !self.settings.open
            && self.right_pane.is_showing_tab(RightPaneTab::Browser);
        self.active_session_id.as_deref().filter(|_| visible)
    }

    /// The commands that make the daemon send live pictures of exactly the page that is
    /// visible. Call it after every change of what is shown.
    pub fn sync_browser_watch(&mut self) -> Vec<ClientCommand> {
        // The daemon forgets what a lost connection watched.
        if self.disconnected.is_some() {
            self.browser_watching = None;
            self.browser_sized = None;
            return Vec::new();
        }
        let visible = self.visible_browser_session().map(str::to_string);
        let rewatch = std::mem::take(&mut self.browser_rewatch) && visible.is_some();
        let watch_changed = visible != self.browser_watching || rewatch;
        let mut commands = if watch_changed {
            self.close_browser_watch()
        } else {
            Vec::new()
        };
        if let (Some(session_id), Some(pane @ (width, height, scale_percent))) =
            (&visible, self.browser_pane)
            && self.browser_sized.as_ref() != Some(&(session_id.clone(), pane))
        {
            self.browser_sized = Some((session_id.clone(), pane));
            commands.push(ClientCommand::ResizeBrowser {
                session_id: session_id.clone(),
                width,
                height,
                scale_percent,
            });
        }
        if watch_changed && let Some(session_id) = visible {
            self.browser_watching = Some(session_id.clone());
            commands.push(ClientCommand::WatchBrowser {
                session_id,
                watch: true,
            });
            commands.push(ClientCommand::GetBrowserInfo {
                workspace_root: None,
            });
        }
        commands
    }

    /// The command that stops the live pictures, for a window that closes.
    pub fn close_browser_watch(&mut self) -> Vec<ClientCommand> {
        self.browser_watching
            .take()
            .map(|session_id| ClientCommand::WatchBrowser {
                session_id,
                watch: false,
            })
            .into_iter()
            .collect()
    }

    /// Forgets the page and what was watched, after a new connection to the daemon or a
    /// command that could not be sent.
    pub fn forget_browser(&mut self) {
        self.browser_watching = None;
        self.browser_sized = None;
        self.right_pane.reset_browser();
    }

    /// Gives control of the visible page back to the agent.
    pub fn give_back_command(&mut self) -> Option<ClientCommand> {
        let session_id = self.visible_browser_session()?.to_string();
        if self.input_focus == InputFocus::BrowserPage {
            self.input_focus = InputFocus::Composer;
        }
        Some(ClientCommand::BrowserTakeover {
            session_id,
            take: false,
        })
    }

    /// The command for input to the visible page. Hover without control is ignored.
    #[must_use]
    pub fn browser_input(&self, input: BrowserInput) -> Option<ClientCommand> {
        let session_id = self.visible_browser_session()?.to_string();
        let browser = &self.right_pane.browser;
        if !browser.has_page() {
            return None;
        }
        if !browser.taken_over
            && matches!(
                input,
                BrowserInput::Mouse {
                    kind: BrowserMouseKind::Move,
                    click_count: 0,
                    ..
                }
            )
        {
            return None;
        }
        Some(ClientCommand::BrowserUserInput { session_id, input })
    }

    /// The command for a key pressed for the page. The second `Escape` in a row gives
    /// control back.
    pub fn browser_key(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        ctrl: bool,
        shift: bool,
        held: bool,
        now: Instant,
    ) -> Option<ClientCommand> {
        if self.right_pane.browser.frame.is_none() {
            if key == "escape" && self.input_focus == InputFocus::BrowserPage {
                self.input_focus = InputFocus::Composer;
            }
            return None;
        }
        if self
            .right_pane
            .browser
            .escape_twice(key == "escape", held, now)
        {
            return self.give_back_command();
        }
        self.browser_input(key_to_input(key, key_char, ctrl, shift)?)
    }

    /// Sends keys to the URL bar.
    pub fn focus_address(&mut self) {
        self.focus_composer();
        self.right_pane.browser.address_reset();
        self.input_focus = InputFocus::BrowserAddress;
    }

    /// The page that Home and a fresh tab show, from the settings.
    #[must_use]
    pub fn browser_home_url(&self) -> &str {
        &self.settings.parsed_config.browser.new_tab_url
    }

    /// What a click of the user on a web link does.
    #[must_use]
    pub fn web_link_action(&self, url: &str) -> WebLinkAction {
        let Some(url) = zeal_core::web_link(url) else {
            return WebLinkAction::Refused("Zeal cannot open that link.");
        };
        if self.settings.parsed_config.browser.open_links == LinkTarget::System {
            return WebLinkAction::System(url);
        }
        match &self.active_session_id {
            Some(session_id) if self.disconnected.is_none() => {
                WebLinkAction::Embedded(ClientCommand::BrowserNavigate {
                    session_id: session_id.clone(),
                    url: url.into(),
                })
            }
            _ => WebLinkAction::Refused("Open a chat to use Zeal's browser for links."),
        }
    }

    /// Asks for the start page in a genuinely fresh, user-opened Browser tab, once. The
    /// daemon does nothing if the session already has a page, which this window may not
    /// have heard of yet.
    pub fn fresh_browser_open_command(&mut self) -> Option<ClientCommand> {
        let session_id = self.visible_browser_session()?.to_string();
        let browser = &mut self.right_pane.browser;
        let is_fresh = browser.phase == BrowserPhase::Closed
            && browser.url.is_empty()
            && !browser.no_browser
            && browser.address_text().is_empty()
            && browser.message.is_none()
            && !browser.home_navigated;
        if !is_fresh {
            return None;
        }
        browser.home_navigated = true;
        Some(ClientCommand::OpenBrowserTab { session_id })
    }

    /// Navigates the visible Browser tab to the default home page.
    pub fn navigate_home_command(&mut self) -> Option<ClientCommand> {
        let session_id = self.visible_browser_session()?.to_string();
        let home = self.browser_home_url().to_string();
        let browser = &mut self.right_pane.browser;
        browser.address_reset();
        browser.overflow_open = false;
        browser.home_navigated = true;
        browser.last_request = Some(AddressEntry::Open(home.as_str().into()));
        self.input_focus = InputFocus::Composer;
        Some(ClientCommand::BrowserNavigate {
            session_id,
            url: home.into(),
        })
    }

    /// Does the last request of the user again, after a failure.
    pub fn retry_browser_command(&mut self) -> Option<ClientCommand> {
        let session_id = self.visible_browser_session()?.to_string();
        let home = self.browser_home_url().to_string();
        let browser = &mut self.right_pane.browser;
        browser.overflow_open = false;
        browser.home_navigated = true;
        Some(match &browser.last_request {
            Some(AddressEntry::Open(url)) => ClientCommand::BrowserNavigate {
                session_id,
                url: url.clone(),
            },
            Some(AddressEntry::Search(query)) => ClientCommand::SearchBrowser {
                session_id,
                query: query.clone(),
            },
            // The daemon redacts queries with `…`: such a URL is not the page.
            None if browser.url.contains('…') && browser.phase != BrowserPhase::Closed => {
                ClientCommand::BrowserUserInput {
                    session_id,
                    input: BrowserInput::Reload,
                }
            }
            None => {
                let url = Some(browser.url.as_str())
                    .filter(|url| !url.is_empty() && !url.contains('…'))
                    .unwrap_or(&home);
                ClientCommand::BrowserNavigate {
                    session_id,
                    url: url.into(),
                }
            }
        })
    }

    /// Reloads the open page, which needs no control of it. Without one, the last request
    /// is done again.
    pub fn reload_browser_command(&mut self) -> Option<ClientCommand> {
        let session_id = self.visible_browser_session()?.to_string();
        let browser = &mut self.right_pane.browser;
        browser.overflow_open = false;
        let open = matches!(browser.phase, BrowserPhase::Ready | BrowserPhase::Loading)
            && (browser.frame.is_some() || browser.message.is_none());
        if browser.taken_over || open {
            return Some(ClientCommand::BrowserUserInput {
                session_id,
                input: BrowserInput::Reload,
            });
        }
        self.retry_browser_command()
    }

    /// Readies the Browser tab for a link that `command` opens in it.
    pub fn prepare_embedded_link(&mut self, command: &ClientCommand) {
        let browser = &mut self.right_pane.browser;
        browser.address_reset();
        browser.home_navigated = true;
        if let ClientCommand::BrowserNavigate { url, .. } = command {
            browser.last_request = Some(AddressEntry::Open(url.clone()));
        }
    }

    /// The command that opens or searches what was typed into the URL bar.
    pub fn navigate_command(&mut self) -> Option<ClientCommand> {
        let typed = self.right_pane.browser.take_address();
        self.input_focus = InputFocus::Composer;
        let entry = parse_address(typed?.expose())?;
        let session_id = self.visible_browser_session()?.to_string();
        let browser = &mut self.right_pane.browser;
        browser.home_navigated = true;
        browser.last_request = Some(entry.clone());
        Some(match entry {
            AddressEntry::Open(url) => ClientCommand::BrowserNavigate { session_id, url },
            AddressEntry::Search(query) => ClientCommand::SearchBrowser { session_id, query },
        })
    }

    /// Drops the picture of the page after a change of the zoom: it has the old scale, and
    /// a click on it would go to another place. The new picture may have arrived already,
    /// so the page is watched again, which sends one.
    fn drop_frame_after_zoom(&mut self, before: u16) {
        if self.settings.parsed_config.browser.zoom_percent != before {
            self.right_pane.browser.frame = None;
            self.browser_rewatch = true;
        }
    }

    /// Returns the terminal key for the active session and active Terminal tab.
    #[must_use]
    pub fn active_terminal_session_key(&self) -> Option<String> {
        let id = self.active_session_id.as_deref()?;
        Some(self.right_pane.active_terminal_key(id))
    }

    /// Returns the embedded terminal screen for the active session/tab, if any.
    #[must_use]
    pub fn active_terminal(&self) -> Option<&TerminalScreen> {
        let key = self.active_terminal_session_key()?;
        self.right_pane.terminal_for_session(&key)
    }

    /// Returns a mutable reference to the active session/tab's terminal screen, if any.
    #[must_use]
    pub fn active_terminal_mut(&mut self) -> Option<&mut TerminalScreen> {
        let key = self.active_terminal_session_key()?;
        self.right_pane.terminal_for_session_mut(&key)
    }

    /// Appends local file paths to the composer attachment list, deduplicating by path.
    pub fn attach_files(&mut self, paths: Vec<std::path::PathBuf>) {
        for path in paths {
            if !self.attached_files.iter().any(|f| f.path == path) {
                self.attached_files.push(AttachedFile::from_path(path));
            }
        }
    }

    /// Appends local file paths to the draft owned by `target_session_id`, even if the
    /// user switched sessions or `SessionCreated` arrived while the file picker was open.
    pub fn attach_files_for_session(
        &mut self,
        target_session_id: Option<&str>,
        paths: Vec<std::path::PathBuf>,
    ) {
        if paths.is_empty() {
            return;
        }
        let resolved_target = match target_session_id {
            Some(sid) => Some(sid.to_string()),
            None => {
                if self.active_session_id.is_none() {
                    self.attach_files(paths);
                    return;
                }
                self.unassigned_adopted_by.clone()
            }
        };
        if let Some(sid) = resolved_target {
            if self.active_session_id.as_deref() == Some(sid.as_str()) {
                self.attach_files(paths);
            } else {
                let draft = self.session_drafts.entry(sid).or_default();
                for path in paths {
                    if !draft.attached_files.iter().any(|f| f.path == path) {
                        draft.attached_files.push(AttachedFile::from_path(path));
                    }
                }
            }
        } else {
            let draft = self
                .unassigned_draft
                .get_or_insert_with(ComposerDraft::default);
            for path in paths {
                if !draft.attached_files.iter().any(|f| f.path == path) {
                    draft.attached_files.push(AttachedFile::from_path(path));
                }
            }
        }
    }

    /// Clears the active composer text, selection, attachments, mentions, and slash state.
    pub fn clear_composer(&mut self) {
        self.composer_text.clear();
        self.composer_selection = None;
        self.attached_files.clear();
        self.mention_suggestions.clear();
        self.mention_selected = 0;
        self.mention_query_in_flight = None;
        self.mention_query_session_id = None;
        self.slash_open = false;
    }

    /// Takes the active composer draft out of the composer, leaving it empty.
    #[must_use]
    pub fn take_composer_draft(&mut self) -> ComposerDraft {
        let draft = self.snapshot_composer_draft();
        self.clear_composer();
        draft
    }

    /// Restores a previously taken [`ComposerDraft`] into the active composer.
    pub fn restore_composer_draft(&mut self, draft: ComposerDraft) {
        self.apply_composer_draft(draft);
    }

    /// Drops any saved in-memory draft for `session_id` (and clears the active composer if it matches).
    pub fn discard_session_draft(&mut self, session_id: &str) {
        self.session_drafts.remove(session_id);
        if self.unassigned_adopted_by.as_deref() == Some(session_id) {
            self.unassigned_adopted_by = None;
        }
        if self.active_session_id.as_deref() == Some(session_id) {
            self.clear_composer();
        }
    }

    /// Records an outgoing mention query so late replies from another session are ignored.
    pub fn mark_mention_query_in_flight(&mut self, session_id: &str, query: &str) {
        self.mention_query_session_id = Some(session_id.to_string());
        self.mention_query_in_flight = Some(query.to_string());
        self.note_mention_query_sent(session_id, query);
    }

    /// Records a sent `ResolveMentionQuery`. Replies carry no session ID and arrive in
    /// send order, so this order identifies which session each reply belongs to.
    pub fn note_mention_query_sent(&mut self, session_id: &str, query: &str) {
        if self.pending_mention_queries.len() >= 32 {
            self.pending_mention_queries.pop_front();
        }
        self.pending_mention_queries
            .push_back((session_id.to_string(), query.to_string()));
    }

    /// Clears any tracked in-flight mention query.
    pub fn clear_mention_query_in_flight(&mut self) {
        self.mention_query_session_id = None;
        self.mention_query_in_flight = None;
    }

    /// Marks the pending session switch as failed so sends stay blocked until a valid switch succeeds.
    pub fn mark_session_switch_failed(&mut self) {
        self.replaying = false;
        self.session_switch_failed = true;
    }

    /// Returns `true` when the active composer has content and a confirmed destination session.
    #[must_use]
    pub fn can_submit_composer(&self) -> bool {
        self.has_workspace()
            && self.active_session_id.is_some()
            && !self.awaiting_session_create
            && !self.replaying
            && !self.session_switch_failed
            && (!self.composer_text.trim().is_empty() || !self.attached_files.is_empty())
    }

    /// Builds `ClientCommand::SendPrompt` for the active session when submission is allowed.
    #[must_use]
    pub fn composer_send_command(&self) -> Option<ClientCommand> {
        if !self.can_submit_composer() {
            return None;
        }
        let session_id = self.active_session_id.clone()?;
        let raw_content = self.composer_text.trim();
        let content =
            format_prompt_with_attachments(raw_content, &self.attached_files, &self.workspace_root);
        Some(ClientCommand::SendPrompt {
            session_id,
            content,
        })
    }

    fn snapshot_composer_draft(&self) -> ComposerDraft {
        let mention_selected = if self.mention_suggestions.is_empty() {
            0
        } else {
            self.mention_selected
                .min(self.mention_suggestions.len() - 1)
        };
        ComposerDraft {
            text: self.composer_text.clone(),
            selection: self.composer_selection,
            attached_files: self.attached_files.clone(),
            mention_suggestions: self.mention_suggestions.clone(),
            mention_selected,
            slash_open: self.slash_open,
        }
    }

    fn apply_composer_draft(&mut self, draft: ComposerDraft) {
        let mention_selected = if draft.mention_suggestions.is_empty() {
            0
        } else {
            draft
                .mention_selected
                .min(draft.mention_suggestions.len() - 1)
        };
        self.composer_text = draft.text;
        self.composer_selection = draft.selection;
        self.attached_files = draft.attached_files;
        self.mention_suggestions = draft.mention_suggestions;
        self.mention_selected = mention_selected;
        self.mention_query_in_flight = None;
        self.mention_query_session_id = None;
        self.slash_open = draft.slash_open;
    }

    fn save_active_composer_draft(&mut self) {
        let draft = self.snapshot_composer_draft();
        if let Some(sid) = self.active_session_id.clone() {
            if draft.is_empty() {
                self.session_drafts.remove(&sid);
            } else {
                self.session_drafts.insert(sid, draft);
            }
        } else if draft.is_empty() {
            self.unassigned_draft = None;
        } else {
            self.unassigned_draft = Some(draft);
        }
    }

    fn load_session_composer_draft(&mut self, session_id: &str) {
        if let Some(draft) = self.session_drafts.remove(session_id) {
            self.apply_composer_draft(draft);
        } else {
            self.clear_composer();
        }
    }

    fn load_unassigned_composer_draft(&mut self) {
        if let Some(draft) = self.unassigned_draft.take() {
            self.apply_composer_draft(draft);
        } else {
            self.clear_composer();
        }
    }

    /// Closes the message actions menu if open.
    pub fn close_message_menu(&mut self) -> bool {
        self.message_menu.take().is_some()
    }

    /// Returns the exact copyable text for `block_idx`, if that block supports Copy.
    #[must_use]
    pub fn copyable_message_text(&self, block_idx: usize) -> Option<&str> {
        match self.blocks.get(block_idx)? {
            ChatBlock::User(text) if !text.is_empty() => Some(text.as_str()),
            ChatBlock::Assistant {
                markdown,
                streaming: false,
                ..
            } if !markdown.trim().is_empty() => Some(markdown.as_str()),
            _ => None,
        }
    }

    /// Indices of all transcript blocks that currently expose Copy / Open in Side Chat actions.
    #[must_use]
    pub fn actionable_message_indices(&self) -> Vec<usize> {
        let hidden: HashSet<usize> = self
            .work_folds()
            .into_iter()
            .filter(|fold| !fold.expanded)
            .flat_map(|fold| fold.blocks)
            .collect();
        (0..self.blocks.len())
            .filter(|idx| !hidden.contains(idx) && self.copyable_message_text(*idx).is_some())
            .collect()
    }

    /// Bodies of the code blocks that an assistant message shows, as Copy code writes them.
    #[must_use]
    pub fn message_code_blocks(&self, block_idx: usize) -> Vec<String> {
        match (
            self.blocks.get(block_idx),
            self.copyable_message_text(block_idx),
        ) {
            (Some(ChatBlock::Assistant { .. }), Some(markdown)) => {
                parse_streaming_markdown(&sanitize_untrusted_text(markdown))
                    .into_iter()
                    .filter_map(|block| match block {
                        MarkdownBlock::CodeBlock { code, .. } => Some(code),
                        _ => None,
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Destinations of the web links that an assistant message shows.
    #[must_use]
    pub fn message_links(&self, block_idx: usize) -> Vec<String> {
        match (
            self.blocks.get(block_idx),
            self.copyable_message_text(block_idx),
        ) {
            (Some(ChatBlock::Assistant { .. }), Some(markdown)) => {
                markdown_links(&crate::markdown::parse_chat(
                    &sanitize_untrusted_text(markdown),
                    self.pull_origin.as_ref(),
                ))
            }
            _ => Vec::new(),
        }
    }

    /// Whether `focus` still refers to a visible transcript action or work disclosure.
    fn is_message_action_valid(&self, focus: MessageActionFocus) -> bool {
        match focus.action {
            MessageActionKind::ToggleWork => self
                .work_folds()
                .iter()
                .any(|fold| fold.summary == focus.block_idx),
            _ => self.copyable_message_text(focus.block_idx).is_some(),
        }
    }

    /// Visible transcript rows that participate in keyboard action focus, in visual order:
    /// `(block_idx, is_work_fold)` where `is_work_fold` uses `fold.summary` as `block_idx`.
    fn focusable_transcript_rows(&self) -> Vec<(usize, bool)> {
        let folds = self.work_folds();
        let hidden: HashSet<usize> = folds
            .iter()
            .filter(|fold| !fold.expanded)
            .flat_map(|fold| fold.blocks.iter().copied())
            .collect();
        let mut rows = Vec::new();
        for idx in 0..self.blocks.len() {
            if let Some(fold) = folds.iter().find(|fold| fold.blocks.first() == Some(&idx)) {
                rows.push((fold.summary, true));
            }
            if !hidden.contains(&idx) && self.copyable_message_text(idx).is_some() {
                rows.push((idx, false));
            }
        }
        rows
    }

    /// Steps keyboard focus across each visible "Worked for" disclosure and each message's
    /// links, code blocks, Copy and Open in Side Chat.
    /// Returns `false` when focus leaves message actions back to the composer.
    pub fn step_message_action_focus(&mut self, backwards: bool) -> bool {
        let rows = self.focusable_transcript_rows();
        if rows.is_empty() {
            self.clear_message_action_focus();
            return false;
        }
        let mut actions = Vec::new();
        for (block_idx, is_work) in rows {
            if is_work {
                actions.push(MessageActionFocus {
                    block_idx,
                    action: MessageActionKind::ToggleWork,
                });
            } else {
                actions.extend(
                    (0..self.message_links(block_idx).len())
                        .flat_map(|n| [MessageActionKind::Link(n), MessageActionKind::CopyLink(n)])
                        .chain(
                            (0..self.message_code_blocks(block_idx).len())
                                .map(MessageActionKind::CopyCode),
                        )
                        .chain([MessageActionKind::Copy, MessageActionKind::OpenInSideChat])
                        .map(|action| MessageActionFocus { block_idx, action }),
                );
            }
        }
        let current = self
            .focused_message_action
            .and_then(|cur| actions.iter().position(|&action| action == cur));
        let next = match current {
            None if backwards => actions.last(),
            None => actions.first(),
            Some(i) if backwards => i.checked_sub(1).and_then(|i| actions.get(i)),
            Some(i) => actions.get(i + 1),
        }
        .copied();
        if let Some(target) = next {
            self.focused_message_action = Some(target);
            self.input_focus = InputFocus::MessageAction;
            true
        } else {
            self.clear_message_action_focus();
            false
        }
    }

    /// Moves focus between actionable transcript rows (messages and "Worked for" disclosures)
    /// while preserving the focused action kind when moving between messages.
    pub fn step_focused_message(&mut self, delta: isize) -> bool {
        let Some(cur) = self.focused_message_action else {
            return false;
        };
        let rows = self.focusable_transcript_rows();
        if rows.is_empty() {
            self.clear_message_action_focus();
            return false;
        }
        let cur_is_work = cur.action == MessageActionKind::ToggleWork;
        let Some(pos) = rows
            .iter()
            .position(|&(idx, is_work)| idx == cur.block_idx && is_work == cur_is_work)
        else {
            self.clear_message_action_focus();
            return false;
        };
        let next_pos = pos.saturating_add_signed(delta).min(rows.len() - 1);
        if next_pos == pos {
            return false;
        }
        let (block_idx, is_work) = rows[next_pos];
        let action = if is_work {
            MessageActionKind::ToggleWork
        } else {
            match cur.action {
                MessageActionKind::ToggleWork => MessageActionKind::Copy,
                MessageActionKind::Link(n) | MessageActionKind::CopyLink(n)
                    if n >= self.message_links(block_idx).len() =>
                {
                    MessageActionKind::Copy
                }
                MessageActionKind::CopyCode(n)
                    if n >= self.message_code_blocks(block_idx).len() =>
                {
                    MessageActionKind::Copy
                }
                action => action,
            }
        };
        self.focused_message_action = Some(MessageActionFocus { block_idx, action });
        self.input_focus = InputFocus::MessageAction;
        true
    }

    /// Clears focused message action and restores composer focus if it owned focus.
    pub fn clear_message_action_focus(&mut self) {
        self.focused_message_action = None;
        if self.input_focus == InputFocus::MessageAction {
            self.input_focus = InputFocus::Composer;
        }
    }

    /// Records temporary "Copied" feedback for `block_idx` and returns its generation token.
    pub fn mark_message_copied(&mut self, block_idx: usize) -> u64 {
        self.copied_message_generation = self.copied_message_generation.wrapping_add(1);
        let generation = self.copied_message_generation;
        let seq = self.block_seqs.get(block_idx).copied().unwrap_or(0);
        self.copied_message = Some(CopiedMessageFeedback {
            block_idx,
            seq,
            generation,
        });
        self.message_menu = None;
        generation
    }

    /// Clears "Copied" feedback only if it still matches `generation`.
    pub fn clear_copied_message_if(&mut self, generation: u64) -> bool {
        if self
            .copied_message
            .is_some_and(|c| c.generation == generation)
        {
            self.copied_message = None;
            true
        } else {
            false
        }
    }

    /// Returns whether `(block_idx, seq)` currently displays "Copied" feedback.
    #[must_use]
    pub fn is_message_copied(&self, block_idx: usize, seq: u64) -> bool {
        self.copied_message
            .is_some_and(|c| c.block_idx == block_idx && c.seq == seq)
    }

    /// Opens a fresh focused Side Chat tab quoting `excerpt` (or the message
    /// text at `source_seq`). Never modifies main draft, scroll, or active turn,
    /// and never auto-sends.
    pub fn open_side_from_message(&mut self, source_seq: u64, excerpt: Option<String>) -> u64 {
        let fallback_text = excerpt.or_else(|| {
            let idx = self.block_seqs.iter().position(|&s| s == source_seq)?;
            match self.blocks.get(idx)? {
                ChatBlock::User(text) => Some(text.clone()),
                ChatBlock::Assistant { markdown, .. } => Some(markdown.clone()),
                _ => None,
            }
        });
        let quote = fallback_text
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty());
        let _ = self.dismiss_tool_chooser(false);
        self.message_menu = None;
        self.focused_message_action = None;
        self.right_pane_open = true;
        self.saved_panes_before_focus = None;
        let tab_id = self.right_pane.open_new_tab(RightPaneTab::SideChat);
        if let Some(side) = self.right_pane.side_mut(tab_id) {
            side.quote = quote;
            side.source_seq = Some(source_seq);
            side.source_session_id = self.active_session_id.clone();
            side.source_notice = None;
        }
        self.input_focus = InputFocus::SideChatInput;
        tab_id
    }

    /// Clears any pending or active main-transcript source reveal state.
    pub fn clear_source_reveal(&mut self) {
        self.focused_message_seq = None;
        self.pending_source_reveal_seq = None;
        self.highlighted_source_seq = None;
        self.highlighted_source_at = None;
    }

    /// Returns the subtle highlight intensity `[0.0, 1.0]` for `seq` at `now`,
    /// or `None` once finished. Honors reduced motion with a static `Some(1.0)`
    /// until cleared.
    #[must_use]
    pub fn source_highlight_opacity(&self, seq: u64, now: Instant) -> Option<f32> {
        if self.highlighted_source_seq != Some(seq) {
            return None;
        }
        if self.appearance.reduced_motion {
            return Some(1.0);
        }
        let started_at = self.highlighted_source_at?;
        let elapsed = now.saturating_duration_since(started_at);
        if elapsed >= SOURCE_HIGHLIGHT_DURATION {
            return None;
        }
        let progress = elapsed.as_secs_f32() / SOURCE_HIGHLIGHT_DURATION.as_secs_f32();
        Some((1.0 - progress).powi(2).clamp(0.0, 1.0))
    }

    /// Reveals and focuses the main transcript message matching `source_seq` strictly by sequence.
    /// Returns `Some(idx)` when found; leaves focus, scroll, and reveal state untouched when missing.
    pub fn return_to_source_message(&mut self, source_seq: u64) -> Option<usize> {
        let idx = self.block_seqs.iter().position(|&s| s == source_seq)?;
        if self
            .work_folds()
            .iter()
            .any(|fold| fold.blocks.contains(&idx))
        {
            self.reveal_work(idx);
        }
        if self.can_focus_conversation() {
            self.focus_conversation();
        } else {
            self.focus_composer();
        }
        self.focused_message_seq = Some(source_seq);
        self.pending_source_reveal_seq = Some(source_seq);
        self.highlighted_source_seq = Some(source_seq);
        self.highlighted_source_at = Some(Instant::now());
        self.chat_scroll_state.pinned_to_bottom = false;
        Some(idx)
    }

    /// Reveals the quoted source message for Side Chat tab `tab_id`, checking
    /// originating session identity first. Keeps draft, attachments, quote, and
    /// source metadata intact in all outcomes. Sets a calm inline `source_notice`
    /// instead of jumping when the source is unavailable.
    pub fn return_side_tab_to_source(&mut self, tab_id: u64) -> Option<usize> {
        let (source_seq, source_session_id) = {
            let side = self.right_pane.side(tab_id)?;
            (side.source_seq, side.source_session_id.clone())
        };
        let Some(seq) = source_seq else {
            if let Some(side) = self.right_pane.side_mut(tab_id) {
                side.source_notice = Some("Original message is no longer available.".to_string());
            }
            return None;
        };
        if let Some(orig_session) = source_session_id.as_deref()
            && self.active_session_id.as_deref() != Some(orig_session)
        {
            if let Some(side) = self.right_pane.side_mut(tab_id) {
                side.source_notice =
                    Some("Original message belongs to another conversation.".to_string());
            }
            return None;
        }
        match self.return_to_source_message(seq) {
            Some(idx) => {
                if let Some(side) = self.right_pane.side_mut(tab_id) {
                    side.source_notice = None;
                }
                Some(idx)
            }
            None => {
                if let Some(side) = self.right_pane.side_mut(tab_id) {
                    side.source_notice =
                        Some("Original message is no longer in this conversation.".to_string());
                }
                None
            }
        }
    }

    /// Removes the attached file at `index` if present.
    pub fn remove_attached_file(&mut self, index: usize) {
        if index < self.attached_files.len() {
            self.attached_files.remove(index);
        }
    }

    pub fn chat_file_request(&mut self, raw: &str) -> Option<ClientCommand> {
        let (path, line) = crate::markdown::file_reference(raw)?;
        let path = path.replace('\\', "/");
        let root = self.execution_directory().replace('\\', "/");
        let path = std::path::Path::new(&path);
        let relative = if path.is_absolute() {
            path.strip_prefix(root).ok()?
        } else {
            path
        };
        if relative.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            return None;
        }
        let path = relative
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        let session_id = self.active_session_id.clone()?;
        let start = line.unwrap_or(1).saturating_sub(20).max(1);
        self.next_file_request_id = self.next_file_request_id.wrapping_add(1).max(1);
        let id = self.next_file_request_id;
        self.pending_chat_file = Some((id, line));
        Some(ClientCommand::ReadWorkspaceFile {
            session_id,
            path,
            start_line: Some(start),
            end_line: Some(start.saturating_add(crate::right_pane::FILE_PAGE_LINES - 1)),
            request_id: Some(id),
        })
    }

    pub(crate) fn request_pull_tab(
        &mut self,
        id: u64,
        section: zeal_protocol::PullTabSection,
    ) -> Option<ClientCommand> {
        let tab = self.right_pane.pull_tabs.get_mut(&id)?;
        self.next_file_request_id = self.next_file_request_id.wrapping_add(1).max(1);
        tab.request_id = self.next_file_request_id;
        tab.section = section;
        tab.expanded_file = None;
        tab.page = None;
        if section == zeal_protocol::PullTabSection::Summary
            && let Some(page) = &tab.summary
        {
            tab.page = Some(Ok(zeal_protocol::PullTabPage::Summary(page.clone())));
            return None;
        }
        Some(ClientCommand::GetPullTab {
            request_id: tab.request_id,
            pull: tab.key.clone(),
            section,
        })
    }

    /// Stamps `request_id` on a `ListWorkspaceFiles` or `ReadWorkspaceFile` command
    /// and tracks its initiating session, tab, and generation so concurrent tabs never collide.
    pub fn track_file_command(&mut self, tab_id: Option<u64>, cmd: ClientCommand) -> ClientCommand {
        let Some(session_id) = self.active_session_id.clone() else {
            return cmd;
        };
        let generation = tab_id.and_then(|id| self.right_pane.files(id)).map_or_else(
            || self.right_pane.active_files().generation,
            |f| f.generation,
        );
        self.next_file_request_id = self.next_file_request_id.wrapping_add(1).max(1);
        let req_id = self.next_file_request_id;
        match cmd {
            ClientCommand::ListWorkspaceFiles {
                session_id: cmd_sid,
                path,
                ..
            } => {
                self.pending_file_requests.insert(
                    req_id,
                    PendingFileRequest {
                        session_id,
                        tab_id,
                        generation,
                    },
                );
                ClientCommand::ListWorkspaceFiles {
                    session_id: cmd_sid,
                    path,
                    request_id: Some(req_id),
                }
            }
            ClientCommand::ReadWorkspaceFile {
                session_id: cmd_sid,
                path,
                start_line,
                end_line,
                ..
            } => {
                self.pending_file_requests.insert(
                    req_id,
                    PendingFileRequest {
                        session_id,
                        tab_id,
                        generation,
                    },
                );
                ClientCommand::ReadWorkspaceFile {
                    session_id: cmd_sid,
                    path,
                    start_line,
                    end_line,
                    request_id: Some(req_id),
                }
            }
            other => other,
        }
    }

    fn resolve_file_response_target(
        &mut self,
        session_id: &str,
        request_id: Option<u64>,
    ) -> Option<Option<u64>> {
        if self.active_session_id.as_deref() != Some(session_id) {
            if let Some(req_id) = request_id {
                self.pending_file_requests.remove(&req_id);
            }
            return None;
        }
        let Some(req_id) = request_id else {
            return Some(None);
        };
        let pending = self.pending_file_requests.remove(&req_id)?;
        if pending.session_id != session_id {
            return None;
        }
        match pending.tab_id {
            Some(tab_id) => {
                let files = self.right_pane.files(tab_id)?;
                if files.generation != pending.generation {
                    return None;
                }
                Some(Some(tab_id))
            }
            None => Some(None),
        }
    }

    /// Appends local file paths to the active Side Chat tab's attachment list.
    pub fn attach_side_files(&mut self, paths: Vec<std::path::PathBuf>) {
        self.right_pane.active_side_mut().attach_files(paths);
    }

    /// Appends local file paths to a specific Side Chat tab's attachment list.
    pub fn attach_side_files_for_tab(&mut self, tab_id: u64, paths: Vec<std::path::PathBuf>) {
        if let Some(side) = self.right_pane.side_mut(tab_id) {
            side.attach_files(paths);
        }
    }

    /// Removes the side chat attached file at `index` from the active Side Chat tab.
    pub fn remove_side_attached_file(&mut self, index: usize) {
        self.right_pane.active_side_mut().remove_attachment(index);
    }

    /// Removes the side chat attached file at `index` from tab `tab_id`.
    pub fn remove_side_attached_file_for_tab(&mut self, tab_id: u64, index: usize) {
        if let Some(side) = self.right_pane.side_mut(tab_id) {
            side.remove_attachment(index);
        }
    }

    /// Updates the active theme polarity and surface style.
    pub fn set_theme(&mut self, mode: ThemeMode, surface: SurfaceStyle) {
        self.theme_preference = match mode {
            ThemeMode::Light => ThemePreference::Light,
            ThemeMode::Dark => ThemePreference::Dark,
        };
        self.theme_mode = mode;
        self.surface_style = surface;
    }

    /// Updates OS dark/light polarity; resolves `theme_mode` live when `System` is selected.
    pub fn set_system_dark(&mut self, dark: bool) {
        self.system_dark = dark;
        if self.theme_preference == ThemePreference::System {
            self.theme_mode = self.theme_preference.resolve(dark);
        }
    }

    /// Applies an [`AppearanceConfig`] from `config.toml` live.
    pub fn apply_appearance_config(&mut self, cfg: &AppearanceConfig) {
        self.theme_preference = ThemePreference::from_config_str(&cfg.theme_mode);
        self.theme_mode = self.theme_preference.resolve(self.system_dark);
        self.surface_style = SurfaceStyle::from_config_str(&cfg.surface_style);
        self.appearance = GuiAppearance {
            theme_preset: ThemePreset::from_config_str(&cfg.theme_preset),
            window_opacity: cfg.window_opacity.clamp(35, 100),
            accent_color: cfg.accent_color.clone(),
            ui_font: crate::fonts::UiFontPreset::from_config_str(&cfg.ui_font),
            mono_font: crate::fonts::MonoFontPreset::from_config_str(&cfg.mono_font),
            ui_font_size: cfg.ui_font_size.clamp(8, 32),
            mono_font_size: cfg.mono_font_size.clamp(8, 32),
            density: UiDensity::from_config_str(&cfg.density),
            reduced_motion: cfg.reduced_motion,
        };
    }

    /// Returns the resolved [`ThemeTokens`] including preset, opacity, and custom accent.
    #[must_use]
    pub fn resolved_theme_tokens(&self) -> ThemeTokens {
        ThemeTokens::for_preset(
            self.appearance.theme_preset,
            self.theme_mode,
            self.surface_style,
            self.appearance.window_opacity,
        )
        .with_accent(
            &self.appearance.accent_color,
            self.theme_mode,
            self.surface_style,
        )
    }

    /// Opens the Plugins & Connections hub popup from `origin` and emits a
    /// read-only catalog refresh. Defers silently while onboarding is blocking
    /// or any permission approval is pending.
    #[must_use]
    pub fn open_connections_hub(&mut self, origin: HubOrigin) -> Vec<ClientCommand> {
        if self.setup.open || self.setup.resolving || !self.pending_approvals.is_empty() {
            return Vec::new();
        }
        if !self.connections.open {
            self.connections.return_focus = self.input_focus;
        }
        self.palette.close();
        let _ = self.dismiss_tool_chooser(false);
        self.search_open = false;
        self.autonomy_menu_open = false;
        self.account_menu_open = false;
        self.model_menu_open = false;
        self.model_search_query.clear();
        self.titlebar_renaming = false;
        self.left_pane.close_thread_menu();
        self.left_pane.cancel_rename();
        self.connections.open = true;
        self.connections.opened_from = origin;
        self.connections.focus = HubFocus::Search;
        vec![
            self.connections
                .request_refresh(self.active_session_id.clone()),
        ]
    }

    /// Opens the Plugins & Connections hub directly on a confirmation step for `key`.
    #[must_use]
    pub fn open_connections_confirmation(
        &mut self,
        origin: HubOrigin,
        key: ConnectionKey,
        confirmation: HubConfirmation,
    ) -> Vec<ClientCommand> {
        let cmds = self.open_connections_hub(origin);
        if self.connections.open {
            self.connections.selected_key = Some(key);
            self.connections.begin_confirmation(confirmation);
        }
        cmds
    }

    /// Closes the Plugins & Connections hub and restores focus when not returning
    /// to an underlying Settings overlay.
    pub fn close_connections_hub(&mut self) {
        let return_focus = self.connections.return_focus;
        let opened_from = self.connections.opened_from;
        self.connections.close();
        if opened_from != HubOrigin::Settings && !self.settings.open {
            self.input_focus = return_focus;
        }
    }

    /// Handles nested Escape inside the Plugins & Connections hub:
    /// confirmation -> detail view -> close popup. Returns `false` if the hub is
    /// closed or an approval modal currently takes priority.
    pub fn handle_connections_escape(&mut self) -> bool {
        if !self.connections.open {
            return false;
        }
        if self.permission_review_open && self.active_pending_approval().is_some() {
            return false;
        }
        if self.connections.confirmation.is_some() {
            self.connections.confirmation = None;
            self.connections.focus = if self.connections.detail_open {
                HubFocus::Detail
            } else {
                HubFocus::List
            };
            return true;
        }
        if self.connections.detail_open {
            self.connections.back_from_detail();
            return true;
        }
        self.close_connections_hub();
        true
    }

    /// Whether identifying values are hidden in what is drawn.
    #[must_use]
    pub fn privacy_mode(&self) -> bool {
        self.settings.parsed_config.privacy.mode
    }

    /// `text` as it may be drawn: without emails or folder paths in privacy mode.
    #[must_use]
    pub fn shown(&self, text: &str) -> String {
        if self.privacy_mode() {
            crate::privacy::mask_text(text)
        } else {
            text.to_string()
        }
    }

    /// A value that is hidden as a whole, as it may be drawn: an account, login, or
    /// repository name, or a folder path, whose end [`Self::shown`] would have to guess.
    #[must_use]
    pub fn shown_name(&self, name: &str) -> String {
        if self.privacy_mode() && !name.is_empty() {
            crate::privacy::HIDDEN.to_string()
        } else {
            name.to_string()
        }
    }

    /// The label `name` of the project at `root` as it may be drawn. Privacy mode
    /// numbers the projects, so that they can still be told apart.
    #[must_use]
    pub fn shown_project(&self, root: &str, name: &str) -> String {
        if !self.privacy_mode() {
            return name.to_string();
        }
        // Called for every drawn project, so chats of one project are merged before the
        // roots are normalized.
        let roots: BTreeSet<&str> = self
            .sessions
            .iter()
            .map(|session| session.workspace_root.trim())
            .chain([self.workspace_root.trim()])
            .collect();
        let roots: BTreeSet<String> = roots
            .into_iter()
            .map(normalize_workspace_key)
            .filter(|root| !root.is_empty())
            .collect();
        let key = normalize_workspace_key(root.trim());
        match roots.iter().position(|root| *root == key) {
            Some(index) => format!("Project {}", index + 1),
            None => "Project".to_string(),
        }
    }

    /// Opens the Settings overlay on `section` and returns commands to load its data.
    #[must_use]
    pub fn open_settings(&mut self, section: SettingsSection) -> Vec<ClientCommand> {
        self.palette.close();
        let _ = self.dismiss_tool_chooser(false);
        self.search_open = false;
        self.autonomy_menu_open = false;
        self.account_menu_open = false;
        self.model_menu_open = false;
        self.model_search_query.clear();
        self.titlebar_renaming = false;
        self.left_pane.close_thread_menu();
        self.left_pane.cancel_rename();
        self.settings.open = true;
        self.settings.feedback_message = None;
        self.settings.feedback_is_error = false;
        let mut cmds = self.select_settings_section(section);
        if !cmds.iter().any(|c| matches!(c, ClientCommand::GetSettings)) {
            cmds.push(ClientCommand::GetSettings);
        }
        cmds
    }

    /// Switches the active Settings section and returns commands to load its data.
    #[must_use]
    pub fn select_settings_section(&mut self, section: SettingsSection) -> Vec<ClientCommand> {
        let sid = self.active_session_id.clone();
        let ws = self.workspace_root.clone();
        self.build_copied = false;
        let mut cmds = self
            .settings
            .commands_for_section(section, sid.as_deref(), &ws);
        if section == SettingsSection::Plugins {
            cmds.push(self.connections.request_refresh(sid));
        }
        cmds
    }

    /// Attempts to close Settings. Cancels an active API key entry first; asks for
    /// confirmation when unsaved edits exist. Returns `true` if Settings closed immediately.
    pub fn request_close_settings(&mut self) -> bool {
        if self.settings.api_key_entry.is_some() {
            self.settings.cancel_api_key_entry();
            return false;
        }
        if self.settings.has_unsaved_changes() {
            self.request_confirmation(PendingConfirmation::DiscardSettingsChanges);
            return false;
        }
        self.close_settings_force();
        true
    }

    /// Closes Settings immediately, discarding any unsaved edits and wiping transient keys.
    pub fn close_settings_force(&mut self) {
        self.settings.close_and_discard();
    }

    /// Handles a request to close the desktop window.
    ///
    /// Returns `true` when the window may close immediately. When Settings has
    /// unsaved edits or an active non-empty API key entry, opens an in-window
    /// confirmation prompt and returns `false`.
    pub fn request_window_close(&mut self) -> bool {
        if self.settings.open && self.settings.has_unsaved_window_close_state() {
            self.request_confirmation(PendingConfirmation::CloseWindowWithUnsavedSettings);
            return false;
        }
        self.settings.cancel_api_key_entry();
        true
    }

    /// Updates the preferred checkout mode (`Local` or `Worktree`).
    ///
    /// Once a session is bound to an active worktree (or creating one), it cannot
    /// be toggled back to the local checkout.
    pub fn set_checkout_mode(&mut self, mode: CheckoutMode) {
        if self.is_worktree_locked() && mode == CheckoutMode::Local {
            return;
        }
        self.checkout_mode = mode;
    }

    /// Returns `true` when the active session is bound to a worktree or creating one.
    #[must_use]
    pub fn is_worktree_locked(&self) -> bool {
        self.active_worktree_id.is_some() || self.worktree_pending
    }

    /// Label shown for the checkout mode control in the composer footer.
    #[must_use]
    pub fn checkout_label(&self) -> &'static str {
        if self.worktree_pending {
            "Creating worktree…"
        } else {
            match self.checkout_mode {
                CheckoutMode::Local => "Local checkout",
                CheckoutMode::Worktree => "Worktree",
            }
        }
    }

    /// Branch label matching the active execution location.
    #[must_use]
    pub fn displayed_branch_label(&self) -> String {
        if let Some(branch) = &self.active_worktree_branch {
            return branch.clone();
        }
        match self.workspace_info.as_ref() {
            Some(info) if !info.is_git_repo => "no git".to_string(),
            Some(info) => info
                .git_branch
                .clone()
                .unwrap_or_else(|| "detached".to_string()),
            None => "no git".to_string(),
        }
    }

    /// Execution directory path for the active session (worktree when bound).
    #[must_use]
    pub fn execution_directory(&self) -> &str {
        self.active_worktree_path
            .as_deref()
            .unwrap_or(&self.workspace_root)
    }

    /// Stores a prompt that will be sent once worktree creation succeeds.
    pub fn queue_worktree_prompt(&mut self, pending: PendingWorktreePrompt) {
        self.worktree_pending = true;
        self.pending_worktree_prompt = Some(pending);
    }

    /// Restores a queued worktree prompt to the composer (when empty) and records a notice.
    pub fn restore_pending_worktree_prompt(
        &mut self,
        pending: PendingWorktreePrompt,
        notice: String,
    ) {
        if self.active_session_id.as_deref() == Some(pending.session_id.as_str())
            && self.composer_text.is_empty()
            && self.attached_files.is_empty()
        {
            self.composer_text = pending.raw_input;
            self.composer_selection = None;
            self.attached_files = pending.attached_files;
        }
        self.blocks.push(ChatBlock::SystemNotice(notice));
    }

    /// Returns the active trailing `@` mention query token in `composer_text`,
    /// or `None` if the composer does not end in a valid mention token (e.g. an
    /// email address like `user@example.com`).
    #[must_use]
    pub fn active_mention_prefix(&self) -> Option<&str> {
        let (_at_idx, _query_start, query) = trailing_mention_span(&self.composer_text)?;
        Some(query)
    }

    /// Replaces the active trailing `@...` token with `insert_text` followed by
    /// a single trailing space. Returns `true` if a replacement occurred.
    pub fn accept_mention(&mut self, insert_text: &str) -> bool {
        let Some((at_idx, _, _)) = trailing_mention_span(&self.composer_text) else {
            return false;
        };
        let mut updated = self.composer_text[..at_idx].to_string();
        updated.push_str(insert_text);
        updated.push(' ');
        self.composer_text = updated;
        self.composer_selection = None;
        self.mention_suggestions.clear();
        self.mention_selected = 0;
        self.mention_query_in_flight = None;
        self.mention_query_session_id = None;
        true
    }

    /// Returns the active terminal font size in logical pixels, honoring `[terminal] font_size`
    /// override when set or falling back to `[appearance] mono_font_size`.
    #[must_use]
    pub fn terminal_mono_px(&self) -> f32 {
        let px_size = self
            .settings
            .parsed_config
            .terminal
            .font_size
            .unwrap_or(self.appearance.mono_font_size)
            .clamp(8, 32);
        f32::from(px_size)
    }

    /// Returns the active terminal row height in logical pixels, scaled to `terminal_mono_px`
    /// and the current UI density.
    #[must_use]
    pub fn terminal_row_height_px(&self) -> f32 {
        let scale = if self.appearance.density.is_compact() {
            1.35
        } else {
            1.55
        };
        (self.terminal_mono_px() * scale).round().max(14.0)
    }

    /// Returns `true` if `session` must remain visible in the sidebar even when
    /// `[desktop] hide_completed_chats` is enabled (pinned, active, running, failed,
    /// or waiting on permission approval).
    #[must_use]
    pub fn session_visible_when_hiding_completed(&self, session: &SessionSummary) -> bool {
        if !self.settings.parsed_config.desktop.hide_completed_chats {
            return true;
        }
        let sid = session.session_id.as_str();
        if session.pinned || self.active_session_id.as_deref() == Some(sid) {
            return true;
        }
        if self.running_sessions.contains(sid)
            || self.failed_sessions.contains(sid)
            || self.approval_sessions.contains(sid)
        {
            return true;
        }
        if self.active_session_id.as_deref() == Some(sid)
            && (self.streaming
                || !self.pending_approvals.is_empty()
                || matches!(self.turn_outcome, SessionTurnOutcome::Failed { .. }))
        {
            return true;
        }
        self.left_pane.tasks.iter().any(|t| {
            t.session_id.as_deref() == Some(sid)
                && matches!(
                    t.status,
                    zeal_protocol::TaskStatus::Queued
                        | zeal_protocol::TaskStatus::Running
                        | zeal_protocol::TaskStatus::Parked
                        | zeal_protocol::TaskStatus::Failed
                )
        })
    }

    /// Returns the authoritative sidebar [`SessionActivity`] for `session_id`.
    #[must_use]
    pub fn session_activity(&self, session_id: &str) -> SessionActivity {
        if let Some(&activity) = self.session_activities.get(session_id) {
            return activity;
        }
        if self.approval_sessions.contains(session_id) {
            SessionActivity::WaitingApproval
        } else if self.running_sessions.contains(session_id) {
            SessionActivity::Working
        } else if self.failed_sessions.contains(session_id) {
            SessionActivity::Failed
        } else {
            SessionActivity::Idle
        }
    }

    /// Returns the instant `session_id` entered its current `Working` state, if any.
    #[must_use]
    pub fn working_session_started_at(&self, session_id: &str) -> Option<Instant> {
        self.working_session_started_at.get(session_id).copied()
    }

    /// Time until the next working mark becomes visible, including with reduced motion.
    #[must_use]
    pub fn next_sidebar_delay(&self, now: Instant) -> Option<Duration> {
        self.working_session_started_at
            .values()
            .filter_map(|started| {
                (*started + Duration::from_millis(180)).checked_duration_since(now)
            })
            .min()
    }

    /// Applies an authoritative `SessionActivity` transition for `session_id`, keeping
    /// the legacy visibility sets and animation start clock in sync.
    fn set_session_activity(&mut self, session_id: &str, activity: SessionActivity) {
        self.session_activities
            .insert(session_id.to_string(), activity);
        match activity {
            SessionActivity::Working => {
                self.running_sessions.insert(session_id.to_string());
                self.approval_sessions.remove(session_id);
                self.failed_sessions.remove(session_id);
                self.pending_approval_ids.remove(session_id);
                self.working_session_started_at
                    .entry(session_id.to_string())
                    .or_insert_with(Instant::now);
            }
            SessionActivity::WaitingApproval => {
                self.approval_sessions.insert(session_id.to_string());
                self.working_session_started_at.remove(session_id);
            }
            SessionActivity::Failed => {
                self.running_sessions.remove(session_id);
                self.approval_sessions.remove(session_id);
                self.pending_approval_ids.remove(session_id);
                self.failed_sessions.insert(session_id.to_string());
                self.working_session_started_at.remove(session_id);
            }
            SessionActivity::Paused | SessionActivity::Interrupted => {
                self.running_sessions.remove(session_id);
                self.approval_sessions.remove(session_id);
                self.pending_approval_ids.remove(session_id);
                self.failed_sessions.remove(session_id);
                self.working_session_started_at.remove(session_id);
            }
            SessionActivity::Completed | SessionActivity::Idle => {
                self.running_sessions.remove(session_id);
                self.approval_sessions.remove(session_id);
                self.pending_approval_ids.remove(session_id);
                self.failed_sessions.remove(session_id);
                self.working_session_started_at.remove(session_id);
            }
        }
    }

    /// Deterministic event reducer shared across live streaming and session replay.
    pub fn apply_event(&mut self, envelope: EventEnvelope) {
        // Track per-session activity status across all sessions so sidebar rows and
        // filters stay accurate for selected and unselected chats alike.
        if !envelope.session_id.is_empty() {
            match &envelope.event {
                ServerEvent::AgentStateChanged { state } => {
                    if state == "idle" {
                        self.running_sessions.remove(&envelope.session_id);
                        self.working_session_started_at.remove(&envelope.session_id);
                        if matches!(
                            self.session_activities.get(&envelope.session_id),
                            Some(SessionActivity::Working)
                        ) {
                            self.session_activities
                                .insert(envelope.session_id.clone(), SessionActivity::Idle);
                        }
                    } else {
                        self.cancelled_turn_seqs.remove(&envelope.session_id);
                        let next = if self
                            .pending_approval_ids
                            .get(&envelope.session_id)
                            .is_some_and(|s| !s.is_empty())
                        {
                            SessionActivity::WaitingApproval
                        } else {
                            SessionActivity::Working
                        };
                        self.running_sessions.insert(envelope.session_id.clone());
                        self.failed_sessions.remove(&envelope.session_id);
                        if next == SessionActivity::Working {
                            self.working_session_started_at
                                .entry(envelope.session_id.clone())
                                .or_insert_with(Instant::now);
                        }
                        self.session_activities
                            .insert(envelope.session_id.clone(), next);
                    }
                }
                ServerEvent::PermissionRequested { request_id, .. } => {
                    self.pending_approval_ids
                        .entry(envelope.session_id.clone())
                        .or_default()
                        .insert(request_id.clone());
                    self.set_session_activity(
                        &envelope.session_id,
                        SessionActivity::WaitingApproval,
                    );
                }
                ServerEvent::PermissionResolved { request_id, .. } => {
                    let still_pending = if let Some(ids) =
                        self.pending_approval_ids.get_mut(&envelope.session_id)
                    {
                        ids.remove(request_id);
                        let empty = ids.is_empty();
                        if empty {
                            self.pending_approval_ids.remove(&envelope.session_id);
                        }
                        !empty
                    } else {
                        false
                    };
                    if !still_pending {
                        let fallback = if self.running_sessions.contains(&envelope.session_id) {
                            SessionActivity::Working
                        } else {
                            SessionActivity::Idle
                        };
                        self.set_session_activity(&envelope.session_id, fallback);
                    }
                }
                ServerEvent::TurnCompleted => {
                    self.cancelled_turn_seqs.remove(&envelope.session_id);
                    self.set_session_activity(&envelope.session_id, SessionActivity::Completed);
                }
                ServerEvent::TurnCancelled => {
                    self.set_session_activity(&envelope.session_id, SessionActivity::Idle);
                }
                ServerEvent::TurnSummary { summary } => {
                    let next = match summary.outcome {
                        zeal_protocol::TurnOutcome::Completed => {
                            self.cancelled_turn_seqs.remove(&envelope.session_id);
                            SessionActivity::Completed
                        }
                        zeal_protocol::TurnOutcome::Failed => {
                            self.cancelled_turn_seqs.remove(&envelope.session_id);
                            SessionActivity::Failed
                        }
                        zeal_protocol::TurnOutcome::Interrupted => {
                            self.cancelled_turn_seqs.remove(&envelope.session_id);
                            SessionActivity::Interrupted
                        }
                        zeal_protocol::TurnOutcome::Cancelled => {
                            self.cancelled_turn_seqs
                                .insert(envelope.session_id.clone(), summary.turn_seq);
                            SessionActivity::Idle
                        }
                    };
                    self.set_session_activity(&envelope.session_id, next);
                }
                ServerEvent::TurnInterrupted { turn_seq, kind, .. } => {
                    let was_manual_cancel =
                        self.cancelled_turn_seqs.get(&envelope.session_id).copied()
                            == Some(*turn_seq);
                    if was_manual_cancel {
                        self.cancelled_turn_seqs.remove(&envelope.session_id);
                        self.set_session_activity(&envelope.session_id, SessionActivity::Idle);
                    } else {
                        let next = match kind {
                            zeal_protocol::TurnFailureKind::Interrupted
                            | zeal_protocol::TurnFailureKind::DaemonRestarted => {
                                SessionActivity::Interrupted
                            }
                            zeal_protocol::TurnFailureKind::Auth
                            | zeal_protocol::TurnFailureKind::RateLimit
                            | zeal_protocol::TurnFailureKind::Other => SessionActivity::Failed,
                        };
                        self.set_session_activity(&envelope.session_id, next);
                    }
                }
                ServerEvent::Error { .. } => {
                    self.cancelled_turn_seqs.remove(&envelope.session_id);
                    self.set_session_activity(&envelope.session_id, SessionActivity::Failed);
                }
                _ => {}
            }
        }
        // Live only: these are not part of the history of a session and have no place
        // in it.
        match &envelope.event {
            ServerEvent::TerminalInfo {
                detected_shells,
                default_shell_label,
            } => {
                self.settings
                    .apply_terminal_info(detected_shells, default_shell_label.clone());
                return;
            }
            ServerEvent::BrowserStatus { session_id, .. }
            | ServerEvent::BrowserFrame { session_id, .. }
            | ServerEvent::BrowserConsoleEvent { session_id, .. } => {
                if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                    self.apply_browser_event(&envelope.event);
                }
                return;
            }
            ServerEvent::BrowserHistory {
                workspace_root,
                entries,
            } => {
                self.settings.apply_browser_history(workspace_root, entries);
                return;
            }
            ServerEvent::BrowserInfo {
                detected,
                profile_bytes,
            } => {
                self.settings.apply_browser_info(detected, *profile_bytes);
                self.right_pane.browser.apply(&envelope.event);
                return;
            }
            _ => {}
        }
        let is_global = matches!(
            envelope.event,
            ServerEvent::SessionList { .. }
                | ServerEvent::SessionActivityChanged { .. }
                | ServerEvent::SessionCreated { .. }
                | ServerEvent::SessionSearchResults { .. }
                | ServerEvent::MentionSuggestions { .. }
                | ServerEvent::WorkspaceInfo { .. }
                | ServerEvent::CommandRejected { .. }
                | ServerEvent::DaemonStopping { .. }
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
                | ServerEvent::DiffUpdated { .. }
                | ServerEvent::SessionChanges { .. }
                | ServerEvent::BranchChanges { .. }
                | ServerEvent::CheckoutBranches { .. }
                | ServerEvent::CheckoutSwitched { .. }
                | ServerEvent::SessionPulls { .. }
                | ServerEvent::SessionPullsUpdated { .. }
                | ServerEvent::GitHubAccounts { .. }
                | ServerEvent::GitPreferences { .. }
                | ServerEvent::RepoPullDiscoveryUpdated { .. }
                | ServerEvent::PullTab { .. }
                | ServerEvent::PullReviewDetails { .. }
                | ServerEvent::PullJobLogExcerpt { .. }
                | ServerEvent::ReviewFeedbackPreview { .. }
                | ServerEvent::ReviewFeedbackSent { .. }
                | ServerEvent::CrossReviewCompleted { .. }
                | ServerEvent::CheckpointList { .. }
                | ServerEvent::WorkspaceFileList { .. }
                | ServerEvent::WorkspaceFileContent { .. }
                | ServerEvent::TerminalStarted { .. }
                | ServerEvent::TerminalOutput { .. }
                | ServerEvent::TerminalExited { .. }
                | ServerEvent::SettingsSnapshot { .. }
                | ServerEvent::SettingsReloaded { .. }
                | ServerEvent::ProfileStatsReport { .. }
                | ServerEvent::SkillSaved { .. }
                | ServerEvent::SkillContent { .. }
                | ServerEvent::AuditLogReport { .. }
                | ServerEvent::DiskUsageReportEvent { .. }
                | ServerEvent::OrphanWorktreesCleaned { .. }
                | ServerEvent::UsageReport { .. }
        );

        if !envelope.session_id.is_empty()
            && matches!(
                &envelope.event,
                ServerEvent::TurnCompleted
                    | ServerEvent::TurnCancelled
                    | ServerEvent::TurnSummary { .. }
                    | ServerEvent::TurnInterrupted { .. }
                    | ServerEvent::Error { .. }
            )
            || (!envelope.session_id.is_empty()
                && matches!(
                    &envelope.event,
                    ServerEvent::AgentStateChanged { state } if state == "idle"
                ))
        {
            self.pending_cancels.remove(&envelope.session_id);
        }

        if !envelope.session_id.is_empty()
            && matches!(
                &envelope.event,
                ServerEvent::TurnCompleted
                    | ServerEvent::TurnCancelled
                    | ServerEvent::TurnSummary { .. }
            )
        {
            let ws = self
                .sessions
                .iter()
                .find(|s| s.session_id == envelope.session_id)
                .map(|s| s.workspace_root.clone())
                .or_else(|| {
                    (self.active_session_id.as_deref() == Some(envelope.session_id.as_str()))
                        .then(|| self.workspace_root.clone())
                });
            self.invalidate_branch_picker_session(&envelope.session_id);
            if let Some(ws) = ws {
                self.invalidate_branch_picker_workspace(&ws);
            }
        }

        if !is_global
            && !envelope.session_id.is_empty()
            && self.active_session_id.as_deref() != Some(envelope.session_id.as_str())
        {
            return;
        }
        if !envelope.session_id.is_empty()
            && self.active_session_id.as_deref() == Some(envelope.session_id.as_str())
            && envelope.seq > self.last_seq
        {
            self.last_seq = envelope.seq;
        }

        self.queued_messages.apply(&envelope.event);
        let event_seq = envelope.seq;
        let blocks_before = self.blocks.len();
        match envelope.event {
            ServerEvent::SessionCreated { session_id, title } => {
                if self.setup.open && self.setup.step == SetupStep::Pending {
                    // Correlate strictly with the originating request and project identity.
                    let expected_root = self.setup.pending_project_root.as_deref();
                    let list_matches =
                        expected_root.is_none_or(|root| same_workspace(&self.workspace_root, root));
                    if !list_matches || self.setup.active_request_id.is_none() {
                        return;
                    }
                    self.setup.session_confirmed = true;
                    self.setup.active_request_id = None;
                    self.setup.pending_project_root = None;
                    self.setup.created_project_dir = None;
                }
                let matches_active = self.active_session_id.as_deref() == Some(session_id.as_str());
                let was_unassigned = self.active_session_id.is_none();
                let should_adopt = self.awaiting_session_create || was_unassigned;
                if matches_active || should_adopt {
                    if was_unassigned {
                        self.unassigned_adopted_by = Some(session_id.clone());
                    }
                    let sync_draft_backend = !matches_active && self.pending_draft_backend_sync;
                    self.pending_draft_backend_sync = false;
                    self.active_session_id = Some(session_id.clone());
                    if sync_draft_backend {
                        self.pending_backend_commands
                            .push(ClientCommand::SetSessionBackend {
                                session_id,
                                backend: self.active_backend,
                                model: self.model.clone(),
                                acp_agent: self.acp_agent.clone(),
                                reasoning_effort: self.reasoning_effort.clone(),
                            });
                    }
                    self.model_report = None;
                    self.reported_window = None;
                    self.awaiting_session_create = false;
                    self.session_switch_failed = false;
                    self.blocks.clear();
                    self.main_composer_dock
                        .snap(crate::anim::ComposerDockMode::Launchpad);
                    self.side_composer_docks.clear();
                    self.focused_message_action = None;
                    self.copied_message = None;
                    self.clear_source_reveal();
                    self.streaming = false;
                    self.reset_turn_progress();
                    self.turn_started_at = None;
                    self.thinking_started_at = None;
                    self.pending_approvals.clear();
                    self.latest_verification = None;
                    self.selected_approval = 0;
                    self.permission_review_open = false;
                    self.session_plan.clear();
                    self.session_subagents.clear();
                    self.turn_outcome = SessionTurnOutcome::Idle;
                    if !matches_active {
                        self.focused_agent_id = None;
                    }
                    self.context_gauge = ContextGauge::default();
                    if matches_active {
                        // A replay. Only the side chat comes again with it.
                        self.right_pane.clear_all_side_entries();
                    } else {
                        self.right_pane.reset_session_views();
                        // A reused blank chat can have a draft. Text typed while waiting
                        // for the session goes after it.
                        if let Some(mut draft) = self
                            .active_session_id
                            .as_ref()
                            .and_then(|id| self.session_drafts.remove(id))
                        {
                            let typed = self.take_composer_draft();
                            if !typed.text.is_empty() {
                                if !draft.text.is_empty() {
                                    draft.text.push_str("\n\n");
                                }
                                draft.text.push_str(&typed.text);
                                draft.selection = None;
                            }
                            for file in typed.attached_files {
                                if !draft.attached_files.iter().any(|f| f.path == file.path) {
                                    draft.attached_files.push(file);
                                }
                            }
                            self.apply_composer_draft(draft);
                        }
                    }
                    self.last_seq = envelope.seq;
                    self.last_checkpoint_failure = None;
                    if let Some(summary) = self
                        .active_session_id
                        .as_deref()
                        .and_then(|sid| self.sessions.iter().find(|s| s.session_id == sid))
                        && !summary.title.is_empty()
                    {
                        self.session_title = summary.title.clone();
                    } else if !title.is_empty() {
                        self.session_title = title;
                    }
                }
            }
            ServerEvent::SessionUpdated {
                session_id,
                autonomy_mode,
                active_backend,
                model,
                acp_agent,
                reasoning_effort,
                account,
            } => {
                self.active_session_id = Some(session_id);
                self.autonomy_mode = autonomy_mode;
                self.active_backend = active_backend;
                self.model = model;
                self.acp_agent = acp_agent;
                self.reasoning_effort = reasoning_effort;
                self.set_account(account);
                self.pending_draft_backend_sync = false;
                self.backend_before_change = None;
                self.sync_context_window_for_active_model();
                self.finish_streaming_assistant();
            }
            ServerEvent::SessionList { sessions } => {
                let removed_ids: Vec<String> = self
                    .sessions
                    .iter()
                    .filter(|old| !sessions.iter().any(|s| s.session_id == old.session_id))
                    .map(|old| old.session_id.clone())
                    .collect();
                for removed_id in removed_ids {
                    self.discard_session_draft(&removed_id);
                    self.forget_branch_picker_session(&removed_id);
                    self.session_activities.remove(&removed_id);
                    self.pending_approval_ids.remove(&removed_id);
                    self.working_session_started_at.remove(&removed_id);
                    self.cancelled_turn_seqs.remove(&removed_id);
                    self.running_sessions.remove(&removed_id);
                    self.approval_sessions.remove(&removed_id);
                    self.failed_sessions.remove(&removed_id);
                }
                // Reconcile authoritative activity snapshot from zeal-core for every session.
                for s in &sessions {
                    self.set_session_activity(&s.session_id, s.activity);
                }
                self.session_drafts
                    .retain(|sid, _| sessions.iter().any(|s| s.session_id == *sid));
                self.pending_cancels
                    .retain(|sid| sessions.iter().any(|s| s.session_id == *sid));
                if let Some(active) = self.active_session_id.as_deref()
                    && let Some(s) = sessions.iter().find(|s| s.session_id == active)
                {
                    if self.workspace_root != s.workspace_root {
                        self.workspace_root.clone_from(&s.workspace_root);
                        self.workspace_info = None;
                        self.trust_banner = None;
                        self.branch_picker_cache.invalidate_session(active);
                        self.branch_picker = None;
                    }
                    self.session_title = s.title.clone();
                    self.autonomy_mode = s.autonomy_mode;
                    if self.backend_before_change.is_none() && !self.pending_draft_backend_sync {
                        self.active_backend = s.active_backend;
                        self.model = s.model.clone();
                        self.acp_agent = s.acp_agent.clone();
                        self.reasoning_effort = s.reasoning_effort.clone();
                        let account = s.account.clone();
                        self.set_account(account);
                        self.sync_context_window_for_active_model();
                    }
                }
                self.sessions = sessions;
                if self.palette.is_open() {
                    self.palette.set_sessions(&self.sessions);
                }
                if self.awaiting_initial_workspace && !self.setup.open && !self.setup.resolving {
                    self.awaiting_initial_workspace = false;
                    if self.active_session_id.is_none() {
                        let _ = self.select_initial_valid_workspace();
                    }
                }
            }
            ServerEvent::SessionActivityChanged {
                session_id,
                activity,
            } => {
                self.set_session_activity(&session_id, activity);
                if let Some(summary) = self
                    .sessions
                    .iter_mut()
                    .find(|s| s.session_id == session_id)
                {
                    summary.activity = activity;
                }
            }
            ServerEvent::ReplayComplete { last_seq, .. } => {
                self.replaying = false;
                self.session_switch_failed = false;
                self.main_composer_dock.snap(if self.is_launchpad() {
                    crate::anim::ComposerDockMode::Launchpad
                } else {
                    crate::anim::ComposerDockMode::Docked
                });
                self.sync_all_side_composer_docks_snapped();
                // What the history holds is shown at once. Only later text is paced.
                self.reply_reveal = self.live_reply().map(|(seq, markdown)| ReplyReveal {
                    seq,
                    shown: markdown.len(),
                    at: Instant::now(),
                });
                if last_seq > self.last_seq {
                    self.last_seq = last_seq;
                }
                // The history is complete, so a prompt that it does not show never arrived.
                let active = self.active_session_id.as_deref();
                if let Some(pending) = &self.pending_submission
                    && active == Some(pending.session_id.as_str())
                {
                    self.restore_submission();
                    self.pending_submission = None;
                    self.status_message =
                        Some("Your last message was not sent. It is back in the composer.".into());
                }
            }
            ServerEvent::UserMessage { content } => {
                self.confirm_submission(event_seq, &content);
                self.recovery_sent = false;
                self.finish_streaming_assistant();
                // A message can arrive during a turn, which goes on.
                if !self.streaming {
                    self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
                    self.streaming = true;
                    self.turn_outcome = SessionTurnOutcome::Working;
                    self.turn_started_at = Some(Instant::now());
                    self.thinking_started_at = None;
                }
                self.chat_scroll_state.pin_to_bottom();
                self.context_gauge.note_unmeasured_bytes(content.len());
                self.blocks.push(ChatBlock::User(content));
                self.sync_main_composer_dock_after_event();
            }
            ServerEvent::AgentStateChanged { state } => {
                if state == "streaming" {
                    self.recovery_sent = false;
                    if !self.streaming {
                        self.streaming = true;
                        self.turn_outcome = SessionTurnOutcome::Working;
                        self.turn_started_at = Some(Instant::now());
                    }
                } else if state == "idle" {
                    if let Some(active) = self.active_session_id.as_deref() {
                        self.pending_cancels.remove(active);
                    }
                    self.streaming = false;
                    self.turn_started_at = None;
                    self.finish_streaming_assistant();
                    self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
                }
            }
            ServerEvent::ThinkingDelta { text } => {
                self.streaming = true;
                self.context_gauge.note_unmeasured_bytes(text.len());
                if self.turn_started_at.is_none() {
                    self.turn_started_at = Some(Instant::now());
                }
                self.chat_scroll_state.mark_streaming_content();
                if self.thinking_started_at.is_none() {
                    self.reply_reveal = None;
                    self.thinking_started_at = Some(Instant::now());
                }
                if let Some(ChatBlock::Assistant {
                    thinking,
                    streaming: true,
                    ..
                }) = self.blocks.last_mut()
                {
                    thinking.push_str(&text);
                } else {
                    self.blocks.push(ChatBlock::Assistant {
                        thinking: text,
                        thinking_expanded: false,
                        markdown: String::new(),
                        streaming: true,
                    });
                }
            }
            ServerEvent::TokenDelta { text } => {
                self.streaming = true;
                self.context_gauge.note_unmeasured_bytes(text.len());
                self.finish_thinking();
                self.chat_scroll_state.mark_streaming_content();
                if let Some(timing) = self.live_timing() {
                    timing.first_text.get_or_insert_with(Instant::now);
                }
                if let Some(ChatBlock::Assistant {
                    markdown,
                    streaming: true,
                    ..
                }) = self.blocks.last_mut()
                {
                    markdown.push_str(&text);
                } else {
                    self.blocks.push(ChatBlock::Assistant {
                        thinking: String::new(),
                        thinking_expanded: false,
                        markdown: text,
                        streaming: true,
                    });
                }
            }
            ServerEvent::ToolCallStarted {
                call_id,
                tool_name,
                input_summary,
                target,
                detail,
            } => {
                self.finish_streaming_assistant();
                self.chat_scroll_state.mark_streaming_content();
                let clean_name = zeal_protocol::sanitize_single_line_text(&tool_name);
                let clean_target = zeal_protocol::sanitize_single_line_text(
                    target.as_deref().unwrap_or(&input_summary),
                );
                let clean_detail = detail
                    .map(|d| zeal_protocol::sanitize_terminal_text(&d))
                    .filter(|d| !d.trim().is_empty());
                let item = ToolActivityItem {
                    call_id,
                    kind: ToolRowKind::from_tool_name(&clean_name),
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
                    expanded: false,
                    inline_lines_shown: DEFAULT_INLINE_TOOL_LINES,
                };
                if let Some(ChatBlock::ToolGroup(group)) = self.blocks.last_mut() {
                    group.items.push(item);
                    if let Some(user_pref) = group.user_expanded {
                        group.expanded = user_pref;
                    }
                } else {
                    self.blocks.push(ChatBlock::ToolGroup(ToolActivityGroup {
                        items: vec![item],
                        expanded: false,
                        user_expanded: None,
                        expanded_exploration_clusters: std::collections::HashSet::new(),
                    }));
                }
            }
            ServerEvent::ToolCallOutput {
                call_id,
                chunk,
                is_error: _,
            } => {
                self.chat_scroll_state.mark_streaming_content();
                if let Some(item) = self.find_tool_item_mut(&call_id) {
                    let clean = zeal_protocol::sanitize_terminal_text(&chunk);
                    append_bounded(&mut item.output, &clean, MAX_TOOL_OUTPUT_BYTES);
                    item.total_output_bytes = item.total_output_bytes.max(item.output.len() as u64);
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
                self.chat_scroll_state.mark_streaming_content();
                if let Some(item) = self.find_tool_item_mut(&call_id) {
                    let resolved = status.unwrap_or(if is_error || item.is_error() {
                        zeal_protocol::ToolCallStatus::Failed
                    } else {
                        zeal_protocol::ToolCallStatus::Completed
                    });
                    item.status = resolved;
                    if duration_ms.is_some() {
                        item.duration_ms = duration_ms;
                    }
                    let clean_summary = zeal_protocol::sanitize_single_line_text(&summary);
                    if !clean_summary.is_empty() {
                        item.result_summary = Some(clean_summary);
                    }
                    if item.output.is_empty()
                        && let Some(preview) = output_preview
                    {
                        let clean_preview = zeal_protocol::sanitize_terminal_text(&preview);
                        append_bounded(&mut item.output, &clean_preview, MAX_TOOL_OUTPUT_BYTES);
                    }
                    if let Some(total) = total_output_bytes {
                        item.total_output_bytes = total.max(item.output.len() as u64);
                    } else {
                        item.total_output_bytes =
                            item.total_output_bytes.max(item.output.len() as u64);
                    }
                    item.has_more_output = has_more_output;
                    item.truncated_at_capture = truncated && !has_more_output;
                }
            }
            ServerEvent::ToolCallOutputPage {
                session_id,
                call_id,
                content,
                offset_bytes,
                retained_bytes: _,
                total_bytes,
                truncated_at_capture,
                has_more,
                ..
            } => {
                if self.active_session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                if let Some(item) = self.find_tool_item_mut(&call_id) {
                    item.loading_more = false;
                    let clean = zeal_protocol::sanitize_terminal_text(&content);
                    if offset_bytes as usize == item.output.len()
                        || (offset_bytes == 0 && item.output.is_empty())
                    {
                        append_bounded(&mut item.output, &clean, MAX_TOOL_OUTPUT_BYTES);
                    }
                    item.total_output_bytes = total_bytes.max(item.output.len() as u64);
                    item.truncated_at_capture = truncated_at_capture;
                    item.has_more_output = has_more;
                    item.inline_lines_shown = item.inline_lines_shown.max(item.output_line_count());
                }
            }
            ServerEvent::PermissionRequested {
                request_id,
                session_id,
                tool_name,
                summary,
                detail,
                details,
            } => {
                self.session_plan.expanded = false;
                if let Some(pos) = self
                    .pending_approvals
                    .iter()
                    .position(|p| p.request_id == request_id)
                {
                    if let Some(existing) = self.pending_approvals.get_mut(pos) {
                        let changed = existing.tool_name != tool_name
                            || existing.summary != summary
                            || existing.detail != detail
                            || existing.details != details;
                        existing.session_id = session_id;
                        existing.tool_name = tool_name;
                        existing.summary = summary;
                        existing.detail = detail;
                        existing.details = details;
                        if changed {
                            existing.inline_fully_visible = false;
                            existing.reviewed_in_modal = false;
                            if pos == self.selected_approval {
                                self.permission_modal_layout_dirty = true;
                            }
                        }
                    }
                } else {
                    let was_empty = self.pending_approvals.is_empty();
                    self.pending_approvals.push_back(PendingApproval {
                        request_id,
                        session_id,
                        tool_name,
                        summary,
                        detail,
                        details,
                        inline_fully_visible: false,
                        reviewed_in_modal: false,
                    });
                    if was_empty {
                        self.selected_approval = 0;
                    }
                }
                if self.connections.open {
                    self.permission_review_open = true;
                }
                self.turn_outcome = SessionTurnOutcome::WaitingApproval {
                    count: self.pending_approvals.len(),
                };
                self.sync_main_composer_dock_after_event();
            }
            ServerEvent::PermissionResolved {
                request_id,
                decision,
                ..
            } => {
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
                        if let Some(active) = self.pending_approvals.get_mut(self.selected_approval)
                        {
                            active.inline_fully_visible = false;
                            active.reviewed_in_modal = false;
                        }
                        self.permission_modal_layout_dirty = true;
                    }
                    if self.pending_approvals.is_empty() {
                        self.permission_review_open = false;
                        self.permission_modal_layout_dirty = false;
                    }
                }
                self.turn_outcome = if !self.pending_approvals.is_empty() {
                    SessionTurnOutcome::WaitingApproval {
                        count: self.pending_approvals.len(),
                    }
                } else if self.streaming {
                    SessionTurnOutcome::Working
                } else {
                    SessionTurnOutcome::Idle
                };
                let label = match decision {
                    PermissionDecision::AllowOnce => "Allowed once",
                    PermissionDecision::AllowSession => "Allowed for session",
                    PermissionDecision::Deny => "Denied",
                };
                self.status_message = Some(format!("Permission: {label}"));
            }
            ServerEvent::UsageUpdated {
                input_tokens,
                cached_tokens,
                output_tokens,
                cost_micros,
                context_window_tokens,
            } => {
                if let Some(limit) = context_window_tokens.filter(|&n| n > 0) {
                    let (backend, requested) = match &self.model_report {
                        Some(report) => (report.backend, report.requested.clone()),
                        None => (self.active_backend, self.model.clone()),
                    };
                    self.reported_window = Some((backend, requested, limit));
                    self.sync_context_window_for_active_model();
                }
                if input_tokens.is_some() || output_tokens.is_some() {
                    self.context_gauge.clear_estimate();
                }
                if let Some(v) = input_tokens {
                    self.context_gauge.input_tokens = v;
                    if output_tokens.is_none() {
                        // A new turn's prompt count already includes prior turn output;
                        // clear stale output_tokens so we don't double-count.
                        self.context_gauge.output_tokens = 0;
                    }
                }
                if let Some(v) = cached_tokens {
                    self.context_gauge.cached_tokens = v;
                }
                if let Some(v) = output_tokens {
                    self.context_gauge.output_tokens = v;
                }
                if let Some(v) = cost_micros {
                    self.context_gauge.cost_micros =
                        self.context_gauge.cost_micros.saturating_add(v);
                }
            }
            ServerEvent::ModelReported { report } => {
                self.model_report = Some(report);
                self.sync_context_window_for_active_model();
            }
            ServerEvent::RateLimitHit {
                backend, message, ..
            } => {
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Rate limit ({}): {message}",
                    backend.as_str()
                )));
            }
            ServerEvent::PlanUpdated {
                explanation,
                entries,
            } => {
                self.session_plan.explanation = explanation;
                self.session_plan.entries = entries;
                if !self.pending_approvals.is_empty() {
                    self.session_plan.expanded = false;
                }
            }
            ServerEvent::TurnCompleted => {
                self.mark_turn_completed();
                self.streaming = false;
                self.turn_started_at = None;
                self.turn_outcome = SessionTurnOutcome::Completed;
                self.finish_streaming_assistant();
                self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
            }
            ServerEvent::TurnCancelled => {
                self.mark_turn_completed();
                self.streaming = false;
                self.turn_started_at = None;
                self.turn_outcome = SessionTurnOutcome::Cancelled;
                self.finish_streaming_assistant();
                self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Cancelled);
            }
            ServerEvent::TurnSummary { summary } => {
                self.mark_turn_completed();
                self.streaming = false;
                self.turn_started_at = None;
                self.finish_streaming_assistant();
                let orphan_status = if summary.outcome == zeal_protocol::TurnOutcome::Failed {
                    zeal_protocol::ToolCallStatus::Failed
                } else {
                    zeal_protocol::ToolCallStatus::Cancelled
                };
                self.finalize_orphan_running_tools(orphan_status);
                self.turn_outcome = match summary.outcome {
                    zeal_protocol::TurnOutcome::Completed => SessionTurnOutcome::Completed,
                    zeal_protocol::TurnOutcome::Failed => SessionTurnOutcome::Failed {
                        message: summary.reason.clone().unwrap_or_default(),
                    },
                    zeal_protocol::TurnOutcome::Interrupted => SessionTurnOutcome::Interrupted,
                    zeal_protocol::TurnOutcome::Cancelled => SessionTurnOutcome::Cancelled,
                };
                let expanded = summary.should_auto_expand();
                // Closing work the reader opened, or scrolled up to follow, would move
                // what they are reading.
                let work_expanded = !self.chat_scroll_state.pinned_to_bottom
                    || self
                        .blocks
                        .iter()
                        .zip(&self.block_seqs)
                        .any(|(block, &seq)| {
                            seq > summary.turn_seq
                                && match block {
                                    ChatBlock::Assistant {
                                        thinking_expanded, ..
                                    } => *thinking_expanded,
                                    ChatBlock::ToolGroup(group) => {
                                        group.user_expanded == Some(true)
                                            || group.items.iter().any(|item| item.expanded)
                                    }
                                    _ => false,
                                }
                        });
                self.blocks
                    .push(ChatBlock::TurnSummary(Box::new(TurnSummaryBlock {
                        summary: *summary,
                        expanded,
                        work_expanded,
                    })));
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
                self.streaming = false;
                self.turn_started_at = None;
                self.finish_thinking();
                if let Some(active) = self.active_session_id.as_deref() {
                    self.pending_cancels.remove(active);
                }
                self.recovery_sent = false;
                self.turn_outcome = match kind {
                    zeal_protocol::TurnFailureKind::Interrupted
                    | zeal_protocol::TurnFailureKind::DaemonRestarted => {
                        SessionTurnOutcome::Interrupted
                    }
                    zeal_protocol::TurnFailureKind::Auth
                    | zeal_protocol::TurnFailureKind::RateLimit
                    | zeal_protocol::TurnFailureKind::Other => SessionTurnOutcome::Failed {
                        message: reason.clone(),
                    },
                };
                // The card says the same as the error before it.
                if let Some(idx) = self.last_turn_error.take()
                    && matches!(self.blocks.get(idx), Some(ChatBlock::SystemNotice(_)))
                {
                    self.blocks.remove(idx);
                    if idx < self.block_seqs.len() {
                        self.block_seqs.remove(idx);
                    }
                }
                self.blocks
                    .push(ChatBlock::Recovery(Box::new(RecoveryBlock {
                        turn_seq,
                        kind,
                        reason,
                        hint,
                        reset_at_unix,
                        has_partial_output,
                        had_side_effects,
                        ambiguous_tools,
                        affected_tools,
                        details_expanded: false,
                    })));
            }
            ServerEvent::Error { message } => {
                self.in_flight = None;
                self.streaming = false;
                self.turn_started_at = None;
                self.turn_outcome = SessionTurnOutcome::Failed {
                    message: message.clone(),
                };
                self.finish_streaming_assistant();
                self.finalize_orphan_running_tools(zeal_protocol::ToolCallStatus::Failed);
                self.last_turn_error = Some(self.blocks.len());
                self.blocks.push(ChatBlock::SystemNotice(message));
            }
            ServerEvent::CommandRejected { reason } => {
                self.in_flight = None;
                if let Some(active) = self.active_session_id.as_deref() {
                    self.pending_cancels.remove(active);
                }
                self.recovery_sent = false;
                if self.replaying || self.awaiting_session_create {
                    self.replaying = false;
                    self.awaiting_session_create = false;
                    self.session_switch_failed = true;
                }
                self.restore_submission();
                // shortcut: CommandRejected carries no command ID, so a concurrent rejection can restore a sent side draft.
                self.right_pane.restore_refused_side_question();
                self.pending_draft_backend_sync = false;
                if let Some(before) = self.backend_before_change.take() {
                    self.active_backend = before.backend;
                    self.model = before.model;
                    self.acp_agent = before.acp_agent;
                    self.reasoning_effort = before.reasoning_effort;
                    self.set_account(before.account);
                    self.sync_context_window_for_active_model();
                }
                self.clear_tool_loading_flags();
                let failed_worktree = std::mem::take(&mut self.worktree_pending);
                self.reject_branch_choice(&reason);
                let was_saving_api_key = self.settings.saving_api_key;
                self.settings.apply_rejection(&reason);
                self.connections.apply_rejection(&reason);
                if self.setup.open {
                    if was_saving_api_key {
                        self.setup.api_key_error = Some(reason.clone());
                        self.settings.cancel_api_key_entry();
                    }
                    if self.setup.awaiting_default_save {
                        self.setup.awaiting_default_save = false;
                        self.setup.pending_advance_to_project = false;
                        self.setup.default_save_error = Some(reason.clone());
                    }
                    if self.setup.awaiting_status_save.take().is_some() {
                        self.setup.status_save_error = Some(reason.clone());
                    }
                    if self.setup.step == SetupStep::Pending && !self.setup.session_confirmed {
                        self.setup.session_create_error = Some(reason.clone());
                        self.setup.active_request_id = None;
                        self.setup.pending_project_root = None;
                        self.setup.step = SetupStep::Project;
                        self.awaiting_session_create = false;
                    }
                }
                if std::mem::take(&mut self.update_check_pending) {
                    self.update_result = Some(format!("Rejected: {reason}"));
                    self.update_state = Some(UpdateState::Failed);
                }
                if failed_worktree {
                    if let Some(pending) = self.pending_worktree_prompt.take() {
                        self.restore_pending_worktree_prompt(
                            pending,
                            format!(
                                "Worktree creation failed; prompt was not sent to the local checkout: {reason}"
                            ),
                        );
                    }
                    self.status_message = Some(format!("Worktree creation failed: {reason}"));
                } else {
                    self.status_message = Some(format!("Rejected: {reason}"));
                }
            }
            ServerEvent::WorkspaceTrustStatus {
                workspace_root,
                state,
                bundle_sha256,
                files,
                notices,
            } => {
                // Only a reply to a query is current. A replayed event is history.
                if event_seq == 0 {
                    self.projects_page.note_trust(&workspace_root, state);
                }
                if same_workspace(&workspace_root, &self.workspace_root) {
                    self.trust_banner = Some(WorkspaceTrustBanner {
                        workspace_root,
                        state,
                        bundle_sha256,
                        files,
                        notices,
                    });
                }
            }
            ServerEvent::WorktreeStatusChanged { worktree } => {
                if matches!(&self.in_flight, Some(PendingConfirmation::DiscardWorktree { worktree_id }) if *worktree_id == worktree.id)
                {
                    self.in_flight = None;
                }
                let wt_workspace = self
                    .sessions
                    .iter()
                    .find(|s| s.session_id == worktree.session_id)
                    .map(|s| s.workspace_root.clone());
                self.invalidate_branch_picker_session(&worktree.session_id);
                if let Some(ws) = wt_workspace {
                    self.invalidate_branch_picker_workspace(&ws);
                }
                // The event does not say who asked, and the user can have left that session.
                if self.active_session_id.as_deref() != Some(worktree.session_id.as_str()) {
                    return;
                }
                self.invalidate_branch_picker_workspace(&self.workspace_root.clone());
                self.worktree_pending = false;
                if worktree.status == WorktreeStatus::Active {
                    self.active_worktree_id = Some(worktree.id);
                    self.active_worktree_path = Some(worktree.path);
                    self.active_worktree_branch = Some(worktree.branch);
                    self.checkout_mode = CheckoutMode::Worktree;
                    self.finish_branch_worktree();
                    self.sync_branch_picker_scope();
                } else {
                    if self.active_worktree_id.as_deref() == Some(worktree.id.as_str()) {
                        self.active_worktree_id = None;
                        self.active_worktree_path = None;
                        self.active_worktree_branch = None;
                        self.checkout_mode = CheckoutMode::Local;
                        self.sync_branch_picker_scope();
                    }
                    if self
                        .pending_worktree_prompt
                        .as_ref()
                        .is_some_and(|p| p.session_id == worktree.session_id)
                        && let Some(pending) = self.pending_worktree_prompt.take()
                    {
                        self.restore_pending_worktree_prompt(
                            pending,
                            "Worktree is not active; prompt was not sent to the local checkout."
                                .to_string(),
                        );
                    }
                    for diffs in self.right_pane.iter_diffs_mut() {
                        if diffs.worktree_id.as_deref() == Some(worktree.id.as_str()) {
                            diffs.reset();
                        }
                    }
                }
            }
            ServerEvent::WorktreeList { worktrees } => {
                let active = self.active_session_id.as_deref();
                let of_session = |w: &WorktreeSummary| active == Some(w.session_id.as_str());
                // The list of a session that was left. The one of this session follows.
                if !worktrees.is_empty() && !worktrees.iter().any(of_session) {
                    return;
                }
                let prev_wt = self.active_worktree_id.clone();
                if let Some(wt) = worktrees
                    .iter()
                    .find(|w| of_session(w) && w.status == WorktreeStatus::Active)
                {
                    self.active_worktree_id = Some(wt.id.clone());
                    self.active_worktree_path = Some(wt.path.clone());
                    self.active_worktree_branch = Some(wt.branch.clone());
                    self.checkout_mode = CheckoutMode::Worktree;
                    self.worktree_pending = false;
                } else {
                    self.active_worktree_id = None;
                    self.active_worktree_path = None;
                    self.active_worktree_branch = None;
                    if !self.worktree_pending {
                        self.checkout_mode = CheckoutMode::Local;
                    }
                }
                if self.active_worktree_id != prev_wt {
                    if let Some(active) = self.active_session_id.clone() {
                        self.invalidate_branch_picker_session(&active);
                    }
                    self.sync_branch_picker_scope();
                }
                let active_wt = self.active_worktree_id.clone();
                for diffs in self.right_pane.iter_diffs_mut() {
                    if diffs.worktree_id.is_some() && diffs.worktree_id != active_wt {
                        diffs.reset();
                    }
                }
            }
            ServerEvent::HandoffCreated {
                from_backend,
                to_backend,
                reason,
                ..
            } => {
                self.finish_streaming_assistant();
                self.blocks.push(ChatBlock::HandoffDivider {
                    from: from_backend,
                    to: to_backend,
                    reason,
                });
            }
            ServerEvent::SessionSearchResults { query, matches } => {
                if query == self.search_query {
                    self.search_results = matches;
                    self.search_selected = 0;
                }
            }
            ServerEvent::MentionSuggestions { query, items } => {
                let session_matches = envelope.session_id.is_empty()
                    || self.active_session_id.as_deref() == Some(envelope.session_id.as_str());
                if session_matches && self.palette.is_open() && self.palette.query() == query {
                    self.palette.set_files(
                        items
                            .iter()
                            .filter(|item| item.kind == MentionSuggestionKind::File)
                            .map(|item| item.label.clone()),
                    );
                }
                let queued_owner = if envelope.session_id.is_empty() {
                    self.pending_mention_queries
                        .iter()
                        .position(|(_, q)| q == &query)
                        .and_then(|pos| self.pending_mention_queries.remove(pos))
                        .map(|(sid, _)| sid)
                } else {
                    None
                };
                let queued_owner_matches = queued_owner
                    .as_deref()
                    .is_none_or(|sid| self.active_session_id.as_deref() == Some(sid));
                let query_matches_in_flight = match (
                    self.mention_query_session_id.as_deref(),
                    self.mention_query_in_flight.as_deref(),
                ) {
                    (Some(sid), Some(in_flight)) => {
                        self.active_session_id.as_deref() == Some(sid)
                            && in_flight == query.as_str()
                    }
                    (None, Some(in_flight)) => in_flight == query.as_str(),
                    _ => false,
                };
                if session_matches
                    && queued_owner_matches
                    && !self.replaying
                    && !self.session_switch_failed
                    && query_matches_in_flight
                    && self.active_mention_prefix() == Some(query.as_str())
                {
                    self.mention_suggestions = items;
                    self.mention_selected = 0;
                }
            }
            ServerEvent::WorkspaceInfo {
                workspace_root,
                hostname,
                git_branch,
                is_git_repo,
            } => {
                if same_workspace(&workspace_root, &self.workspace_root) {
                    let changed = self.workspace_info.as_ref().is_some_and(|prev| {
                        prev.git_branch != git_branch || prev.is_git_repo != is_git_repo
                    });
                    self.workspace_info = Some(WorkspaceInfoState {
                        workspace_root: workspace_root.clone(),
                        hostname,
                        git_branch,
                        is_git_repo,
                    });
                    if changed {
                        self.invalidate_branch_picker_workspace(&workspace_root);
                    }
                }
            }
            ServerEvent::CheckoutBranches { session_id, list } => {
                self.apply_checkout_branches(session_id, list);
            }
            ServerEvent::CheckoutSwitched { session_id, branch } => {
                if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                    self.apply_checkout_switched(branch);
                } else if let Some(ws) = self
                    .sessions
                    .iter()
                    .find(|s| s.session_id == session_id)
                    .map(|s| s.workspace_root.clone())
                {
                    self.invalidate_branch_picker_workspace(&ws);
                } else {
                    self.invalidate_branch_picker_session(&session_id);
                }
            }
            ServerEvent::CheckpointList {
                session_id,
                checkpoints,
            } => {
                if self.active_session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                if checkpoints.is_empty() {
                    self.status_message = Some("No checkpoints available to rewind.".to_string());
                } else {
                    let latest = &checkpoints[0];
                    self.status_message = Some(format!(
                        "{} checkpoint(s); latest: {} ({})",
                        checkpoints.len(),
                        latest.checkpoint_id,
                        latest.summary
                    ));
                }
                self.right_pane.checkpoints.set_checkpoints(checkpoints);
            }
            ServerEvent::CheckpointCreated { checkpoint } => {
                self.right_pane.checkpoints.push_created(checkpoint);
            }
            ServerEvent::CheckpointRestored {
                checkpoint_id,
                restored_files,
                deleted_files,
                skipped,
                ..
            } => {
                if matches!(
                    self.in_flight,
                    Some(PendingConfirmation::RewindCheckpoint { .. })
                ) {
                    self.in_flight = None;
                }
                self.right_pane.checkpoints.record_restored(
                    &checkpoint_id,
                    restored_files,
                    deleted_files,
                    &skipped,
                );
                self.invalidate_branch_picker_workspace(&self.workspace_root.clone());
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Rewound to {checkpoint_id} ({restored_files} restored, {deleted_files} deleted)"
                )));
                // Part of the conversation may no longer exist; load what is left.
                if !self.replaying
                    && let Some(session_id) = self.active_session_id.clone()
                {
                    self.replaying = true;
                    self.pending_connection_commands
                        .push(ClientCommand::ResyncSession { session_id });
                }
            }
            ServerEvent::HookCompleted {
                stage,
                hook,
                ok,
                detail,
            } => {
                if !ok {
                    self.latest_verification = Some(ActivityVerification {
                        label: hook.clone(),
                        detail: if detail.trim().is_empty() {
                            format!("{} failed", stage.as_str())
                        } else {
                            detail.clone()
                        },
                        failed: true,
                    });
                    self.blocks.push(ChatBlock::SystemNotice(format!(
                        "Hook {hook} ({}) failed: {detail}",
                        stage.as_str()
                    )));
                } else if matches!(stage, HookStage::OnStop | HookStage::PreMerge) {
                    self.latest_verification = Some(ActivityVerification {
                        label: hook,
                        detail: if detail.trim().is_empty() {
                            "Passed".to_string()
                        } else {
                            detail
                        },
                        failed: false,
                    });
                }
            }
            ServerEvent::VerificationFailed {
                hook,
                attempt,
                max_attempts,
                feedback,
            } => {
                self.latest_verification = Some(ActivityVerification {
                    label: hook.clone(),
                    detail: format!("Failed ({attempt}/{max_attempts}): {feedback}"),
                    failed: true,
                });
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Verification '{hook}' failed ({attempt}/{max_attempts}): {feedback}"
                )));
            }
            ServerEvent::ContextCompacted {
                tokens_before,
                tokens_after,
                ..
            } => {
                self.context_gauge.apply_compaction(tokens_after);
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Context compacted: {tokens_before} → {tokens_after} tokens"
                )));
            }
            ServerEvent::ContextCompactionFailed { reason } => {
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Context compaction failed: {reason}"
                )));
            }
            ServerEvent::ExtensionNotice { source, message } => {
                self.blocks
                    .push(ChatBlock::SystemNotice(format!("[{source}] {message}")));
            }
            ServerEvent::SideChatQuestion {
                content,
                fresh,
                thread_id,
                ..
            } => {
                let target_tab = self.right_pane.side_tab_id_for_thread(thread_id.as_deref());
                let routed =
                    self.right_pane
                        .route_side_question(envelope.seq, content, fresh, thread_id);
                if routed && let Some(tab_id) = target_tab {
                    let dock = self.side_composer_docks.entry(tab_id).or_insert_with(|| {
                        crate::anim::ComposerDockTransition::new(
                            crate::anim::ComposerDockMode::Launchpad,
                        )
                    });
                    if self.replaying {
                        dock.snap(crate::anim::ComposerDockMode::Docked);
                    } else if dock.mode() != crate::anim::ComposerDockMode::Docked {
                        dock.transition_to(
                            crate::anim::ComposerDockMode::Docked,
                            Instant::now(),
                            self.appearance.reduced_motion,
                        );
                    }
                }
            }
            ServerEvent::SideChatAnswer {
                question_seq,
                content,
                error,
            } => {
                self.right_pane
                    .route_side_answer(question_seq, content, error);
            }
            ServerEvent::SideChatPromoted { question_seq } => {
                self.right_pane.route_side_promoted(question_seq);
            }
            ServerEvent::DiffUpdated { worktree_id, files } => {
                if !envelope.session_id.is_empty()
                    && self.active_session_id.as_deref() != Some(envelope.session_id.as_str())
                {
                    return;
                }
                // An answer does not say which session asked, and the user can have left it.
                if envelope.session_id.is_empty()
                    && !self.right_pane.active_diffs().awaits(&worktree_id)
                {
                    return;
                }
                let expand_diffs = self.settings.parsed_config.files.expand_diffs;
                for diffs in self.right_pane.iter_diffs_mut() {
                    diffs.apply_diff(worktree_id.clone(), files.clone());
                    diffs.open_new_worktree_files(expand_diffs);
                }
            }
            ServerEvent::WorktreeMerged {
                worktree_id,
                applied_files,
                applied_hunks,
                applied_hunk_ids,
            } => {
                if matches!(&self.in_flight, Some(PendingConfirmation::MergeWorktreeHunks { worktree_id: merged, .. }) if *merged == worktree_id)
                {
                    self.in_flight = None;
                }
                for diffs in self.right_pane.iter_diffs_mut() {
                    diffs.record_merged(
                        &worktree_id,
                        applied_hunk_ids.clone(),
                        &applied_files,
                        applied_hunks,
                    );
                }
                self.status_message = Some(format!(
                    "Merged {applied_hunks} hunk(s) across {} file(s)",
                    applied_files.len()
                ));
                self.invalidate_branch_picker_workspace(&self.workspace_root.clone());
            }
            ServerEvent::CrossReviewCompleted { review } => {
                if self.active_session_id.as_deref() == Some(review.session_id.as_str()) {
                    for diffs in self.right_pane.iter_diffs_mut() {
                        diffs.apply_review(review.clone());
                    }
                }
            }
            ServerEvent::WorkspaceFileList {
                session_id,
                path,
                entries,
                request_id,
            } => {
                let Some(target) = self.resolve_file_response_target(&session_id, request_id)
                else {
                    return;
                };
                match target {
                    Some(tab_id) => {
                        if let Some(files) = self.right_pane.files_mut(tab_id) {
                            files.apply_file_list(path, entries);
                        }
                    }
                    None => {
                        self.right_pane
                            .active_files_mut()
                            .apply_file_list(path, entries);
                    }
                }
            }
            ServerEvent::WorkspaceFileContent {
                session_id,
                path,
                start_line,
                total_lines,
                truncated,
                content,
                request_id,
            } => {
                if let Some((id, line)) = self.pending_chat_file
                    && request_id == Some(id)
                {
                    self.pending_chat_file = None;
                    if self.active_session_id.as_deref() != Some(&session_id) {
                        return;
                    }
                    if line.is_some_and(|n| {
                        n > total_lines
                            || n < start_line
                            || n - start_line >= content.lines().count()
                    }) {
                        self.status_message = Some("That line is unavailable in this file.".into());
                        return;
                    }
                    let existing = self
                        .right_pane
                        .tab_entries
                        .iter()
                        .find(|entry| {
                            self.right_pane.open_file_path_for_tab(**entry) == Some(path.as_str())
                        })
                        .map(|e| e.id);
                    let tab_id = existing.unwrap_or_else(|| {
                        self.right_pane
                            .open_new_tab(crate::right_pane::RightPaneTab::Files)
                    });
                    self.right_pane.activate_tab_id(tab_id);
                    self.right_pane_open = true;
                    self.saved_panes_before_focus = None;
                    if let Some(files) = self.right_pane.files_mut(tab_id) {
                        files.generation = files.generation.wrapping_add(1);
                        files.expect_file(path.clone());
                        files.apply_file_content(path, start_line, total_lines, truncated, content);
                        files.compact_show_code = true;
                        files.reveal_line = Some(line.unwrap_or(1));
                        if let Some(n) = line {
                            files.select_lines(n, n);
                        }
                    }
                    // A tab opened for this link has no tree yet.
                    if existing.is_none() {
                        if let Some(files) = self.right_pane.files_mut(tab_id) {
                            files.expect_dir(None);
                        }
                        let command = self.track_file_command(
                            Some(tab_id),
                            ClientCommand::ListWorkspaceFiles {
                                session_id,
                                path: None,
                                request_id: None,
                            },
                        );
                        self.pending_backend_commands.push(command);
                    }
                    return;
                }
                let Some(target) = self.resolve_file_response_target(&session_id, request_id)
                else {
                    return;
                };
                match target {
                    Some(tab_id) => {
                        if let Some(files) = self.right_pane.files_mut(tab_id) {
                            files.apply_file_content(
                                path,
                                start_line,
                                total_lines,
                                truncated,
                                content,
                            );
                        }
                    }
                    None => {
                        self.right_pane.active_files_mut().apply_file_content(
                            path,
                            start_line,
                            total_lines,
                            truncated,
                            content,
                        );
                    }
                }
            }
            ServerEvent::TerminalStarted {
                session_id,
                terminal_id,
                output_seq,
                tail,
            } => {
                self.right_pane
                    .apply_terminal_started(&session_id, terminal_id, output_seq, &tail);
            }
            ServerEvent::TerminalOutput {
                session_id,
                terminal_id,
                output_seq,
                data,
            } => {
                self.right_pane
                    .apply_terminal_output(&session_id, terminal_id, output_seq, &data);
            }
            ServerEvent::TerminalExited {
                session_id,
                terminal_id,
                exit_code,
            } => {
                self.right_pane
                    .apply_terminal_exit(&session_id, terminal_id, exit_code);
            }
            ServerEvent::TaskQueueUpdated { tasks } => {
                self.left_pane.set_tasks(tasks);
            }
            ServerEvent::SubagentUpdated { agent } => {
                let matches_active =
                    self.active_session_id.as_deref() == Some(agent.session_id.as_str());
                self.left_pane.upsert_subagent(agent.clone());
                if matches_active {
                    self.upsert_session_subagent(agent);
                }
            }
            ServerEvent::SubagentList { session_id, agents } => {
                let matches_active = session_id.is_some()
                    && self.active_session_id.as_deref() == session_id.as_deref();
                for agent in agents {
                    self.left_pane.upsert_subagent(agent.clone());
                    if matches_active {
                        self.upsert_session_subagent(agent);
                    }
                }
            }
            ServerEvent::ProviderHealthUpdated { providers } => {
                self.setup.provider_health = providers.clone();
                self.left_pane.set_providers(providers);
            }
            ServerEvent::ProviderLoginUpdated { status } => {
                self.provider_login.apply_status(status);
            }
            ServerEvent::ProviderLoginPrompt {
                login_id,
                url,
                user_code,
            } => {
                self.provider_login.apply_prompt(&login_id, url, user_code);
            }
            ServerEvent::ProviderModelsUpdated { providers } => {
                self.all_provider_models = providers;
                self.sync_provider_models();
                self.sync_context_window_for_active_model();
            }
            ServerEvent::SettingsSnapshot {
                raw_toml,
                sha256,
                provider_keys,
                available_backends,
                restart_required,
                problem,
                sandbox_support,
                setup_status,
                has_prior_sessions,
                provider_health,
            } => {
                self.settings.sandbox_support = sandbox_support;
                self.available_backends = available_backends;
                self.setup.status = setup_status;
                self.setup.has_prior_sessions = has_prior_sessions;
                if !provider_health.is_empty() {
                    self.setup.provider_health = provider_health.clone();
                    self.left_pane.set_providers(provider_health);
                }
                let has_appearance_section = toml::from_str::<toml::Table>(raw_toml.expose())
                    .ok()
                    .is_some_and(|tbl| tbl.contains_key("appearance"));
                let review = self.settings.review_defaults(&self.workspace_root);
                let zoom = self.settings.parsed_config.browser.zoom_percent;
                let parsed = self.settings.apply_settings_update(
                    raw_toml,
                    sha256,
                    provider_keys,
                    restart_required,
                    problem.clone(),
                    false,
                );
                self.drop_frame_after_zoom(zoom);
                self.apply_review_defaults(review);
                if let Some(cfg) = parsed {
                    self.auto_mode_acknowledged |= cfg.permissions.auto_mode_acknowledged;
                    self.shortcuts = Shortcuts::from_config(
                        Preset::from_name(&cfg.keybindings.preset),
                        &cfg.keybindings.bindings,
                    );
                    if has_appearance_section {
                        self.apply_appearance_config(&cfg.appearance);
                    }
                    self.right_pane
                        .apply_terminal_scrollback_limit(cfg.terminal.scrollback_lines);
                    if self.setup.status.is_none() {
                        self.setup.status = cfg.desktop.setup_status;
                    }
                }
                if self.setup.resolving {
                    let _ = self.resolve_setup_on_settings();
                }
                self.sync_setup_acks(problem.as_deref());
                self.sync_context_window_for_active_model();
            }
            ServerEvent::SettingsReloaded {
                raw_toml,
                sha256,
                provider_keys,
                available_backends,
                restart_required,
                problem,
                sandbox_support,
                setup_status,
                has_prior_sessions,
                provider_health,
            } => {
                self.settings.sandbox_support = sandbox_support;
                self.available_backends = available_backends;
                self.setup.status = setup_status;
                self.setup.has_prior_sessions = has_prior_sessions;
                if !provider_health.is_empty() {
                    self.setup.provider_health = provider_health.clone();
                    self.left_pane.set_providers(provider_health);
                }
                let review = self.settings.review_defaults(&self.workspace_root);
                let zoom = self.settings.parsed_config.browser.zoom_percent;
                let parsed = self.settings.apply_settings_update(
                    raw_toml,
                    sha256,
                    provider_keys,
                    restart_required,
                    problem.clone(),
                    true,
                );
                self.drop_frame_after_zoom(zoom);
                self.apply_review_defaults(review);
                if let Some(cfg) = parsed {
                    self.auto_mode_acknowledged |= cfg.permissions.auto_mode_acknowledged;
                    self.shortcuts = Shortcuts::from_config(
                        Preset::from_name(&cfg.keybindings.preset),
                        &cfg.keybindings.bindings,
                    );
                    self.apply_appearance_config(&cfg.appearance);
                    self.right_pane
                        .apply_terminal_scrollback_limit(cfg.terminal.scrollback_lines);
                    if self.setup.status.is_none() {
                        self.setup.status = cfg.desktop.setup_status;
                    }
                }
                if self.setup.open && self.setup.step == SetupStep::Agent {
                    self.setup.api_key_error = None;
                }
                self.sync_setup_acks(problem.as_deref());
                self.refresh_git_preferences();
                self.sync_context_window_for_active_model();
                if let Some(cmd) = self.connections.invalidate_for_settings_reload() {
                    self.pending_connection_commands.push(cmd);
                } else if self.settings.open
                    && self.settings.section == SettingsSection::Plugins
                    && !self.connections.awaiting_post_save_refresh
                    && !self.connections.mutating
                {
                    let cmd = self
                        .connections
                        .request_refresh(self.active_session_id.clone());
                    self.pending_connection_commands.push(cmd);
                }
            }
            ServerEvent::ProfileStatsReport { stats } => {
                self.settings.apply_profile_stats(stats);
            }
            ServerEvent::UsageReport { days, rows } => {
                self.settings.apply_usage_report(days, rows);
            }
            ServerEvent::ExtensionList {
                servers,
                plugins,
                skills,
            } => {
                self.settings.apply_extension_list(servers, plugins, skills);
            }
            ServerEvent::ConnectionsSnapshot {
                request_id,
                session_id,
                revision,
                workspace_trusted,
                plugins_dir_hint,
                entries,
            } => {
                self.connections.apply_snapshot(
                    request_id,
                    session_id,
                    revision,
                    workspace_trusted,
                    plugins_dir_hint,
                    entries,
                );
            }
            ServerEvent::ConnectionSetupChecked {
                request_id,
                key,
                revision,
                prerequisites,
                ready_to_connect,
                detail,
            } => {
                self.connections.apply_setup_checked(
                    request_id,
                    key,
                    revision,
                    prerequisites,
                    ready_to_connect,
                    detail,
                );
            }
            ServerEvent::ConnectionUpdated {
                request_id,
                action,
                revision,
                note,
            } => {
                if let Some(refresh_cmd) = self.connections.apply_updated(
                    request_id,
                    action,
                    revision,
                    note,
                    self.active_session_id.clone(),
                ) {
                    self.pending_connection_commands.push(refresh_cmd);
                }
            }
            ServerEvent::ConnectionActionFailed { request_id, reason } => {
                self.connections.apply_action_failed(request_id, reason);
            }
            ServerEvent::SkillContent {
                name,
                scope,
                path,
                content,
                sha256,
            } => {
                self.settings
                    .apply_skill_content(name, scope, path, content, sha256);
            }
            ServerEvent::SkillSaved { name, path, sha256 } => {
                self.settings.apply_skill_saved(name, path, sha256);
            }
            ServerEvent::AuditLogReport { entries } => {
                self.settings.apply_audit_log(entries);
            }
            ServerEvent::MemoryList { memories } => {
                self.settings.apply_memory_list(memories);
            }
            ServerEvent::MemoryChanged { change, memory } => match change {
                MemoryChange::Saved => {
                    if let Some(existing) = self
                        .settings
                        .memories
                        .iter_mut()
                        .find(|m| m.id == memory.id)
                    {
                        *existing = memory;
                    } else if self.settings.memory_filter.trim().is_empty() {
                        // With a filter only the daemon knows whether it belongs here.
                        self.settings.memories.push(memory);
                    }
                }
                MemoryChange::Approved => {
                    if let Some(existing) = self
                        .settings
                        .memories
                        .iter_mut()
                        .find(|m| m.id == memory.id)
                    {
                        *existing = memory;
                    }
                }
                MemoryChange::Deleted => {
                    self.settings.memories.retain(|m| m.id != memory.id);
                }
            },
            ServerEvent::DiskUsageReportEvent { report } => {
                if let Some(req_ws) = self.settings.requested_storage_workspace()
                    && !same_workspace(req_ws, &self.workspace_root)
                {
                    return;
                }
                self.settings.apply_disk_usage(report);
            }
            ServerEvent::OrphanWorktreesCleaned { removed, kept } => {
                if let Some(req_ws) = self.settings.requested_storage_workspace()
                    && !same_workspace(req_ws, &self.workspace_root)
                {
                    return;
                }
                self.settings.apply_orphan_cleanup(removed, kept);
            }
            ServerEvent::UpdateStatus {
                latest_version,
                message,
                state,
                ..
            } => self.apply_update_status(latest_version, message, state),
            ServerEvent::CheckpointFailed { kind, reason } => {
                let label = match kind {
                    CheckpointKind::Turn => "Checkpoint",
                    CheckpointKind::PreShell => "Pre-shell checkpoint",
                    CheckpointKind::Safety => "Safety checkpoint",
                };
                let clean_reason = reason.trim();
                let dedupe_key = (
                    self.active_session_id.clone().unwrap_or_default(),
                    clean_reason.to_string(),
                );
                if self.last_checkpoint_failure.as_ref() != Some(&dedupe_key) {
                    let msg = format!("{label} unavailable: {clean_reason}");
                    self.last_checkpoint_failure = Some(dedupe_key);
                    self.blocks.push(ChatBlock::SystemNotice(msg.clone()));
                    self.status_message = Some(msg);
                }
            }
            ServerEvent::ContextTainted { .. }
            | ServerEvent::PinnedContext { .. }
            | ServerEvent::ContextAttached { .. }
            | ServerEvent::BrowserStatus { .. }
            | ServerEvent::BrowserFrame { .. }
            | ServerEvent::BrowserConsoleEvent { .. } => {}
            ServerEvent::SessionChanges {
                session_id,
                generation,
                checkout,
                status,
            } => {
                if self.active_session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                match &status {
                    zeal_protocol::SessionChangesStatus::Detail { file, .. } => {
                        let Some(index) = self.changes_expected_detail.iter().position(
                            |(sid, expected_gen, path)| {
                                sid == &session_id
                                    && *expected_gen == generation
                                    && path == &file.path
                            },
                        ) else {
                            return;
                        };
                        self.changes_expected_detail.remove(index);
                        // The row can be open in a Review tab that is not the active one.
                        for diffs in self.right_pane.iter_diffs_mut() {
                            diffs.changes.apply_status(status.clone());
                        }
                        self.right_pane.active_diffs_mut().checkout = Some(checkout);
                    }
                    zeal_protocol::SessionChangesStatus::Unavailable { reason } => {
                        let detail = self.changes_expected_detail.iter().position(
                            |(sid, expected_gen, _)| {
                                sid == &session_id && *expected_gen == generation
                            },
                        );
                        let matches_summary = self.changes_expected_summary.as_ref().is_some_and(
                            |(sid, expected_gen)| sid == &session_id && *expected_gen == generation,
                        );
                        if let Some(index) = detail {
                            let (.., path) = self.changes_expected_detail.remove(index);
                            for diffs in self.right_pane.iter_diffs_mut() {
                                diffs.changes.fail(&path, reason.clone());
                            }
                        } else if matches_summary {
                            self.changes_expected_summary = None;
                            self.right_pane
                                .active_diffs_mut()
                                .apply_session_changes(checkout, status);
                        }
                    }
                    zeal_protocol::SessionChangesStatus::Pending { .. }
                    | zeal_protocol::SessionChangesStatus::Summary { .. } => {
                        let matches = self.changes_expected_summary.as_ref().is_some_and(
                            |(sid, expected_gen)| sid == &session_id && *expected_gen == generation,
                        );
                        if !matches {
                            return;
                        }
                        self.changes_expected_summary = None;
                        let diffs = self.right_pane.active_diffs_mut();
                        diffs.apply_session_changes(checkout, status);
                        diffs
                            .changes
                            .open_new_files(self.settings.parsed_config.files.expand_diffs);
                        // Files that already wait keep their place, so each one gets its turn.
                        for path in diffs.changes.expanded.keys() {
                            if !self.changes_stale_details.contains(path) {
                                self.changes_stale_details.push(path.clone());
                            }
                        }
                    }
                }
            }
            ServerEvent::BranchChanges {
                session_id,
                generation,
                comparison,
                status,
            } => {
                if self.active_session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                if let Some(diffs) = self
                    .right_pane
                    .iter_diffs_mut()
                    .find(|d| d.branch.awaits_generation(generation))
                {
                    diffs.branch.apply_reply(generation, comparison, status);
                    diffs
                        .branch
                        .list
                        .open_new_files(self.settings.parsed_config.files.expand_diffs);
                }
            }
            ServerEvent::SessionPulls {
                session_id,
                generation,
                discovery_enabled,
                origin,
                branch,
                pulls,
                suggestions,
                discovery_outcome,
            } => {
                if self.active_session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                let matches = self
                    .pulls_expected
                    .as_ref()
                    .is_some_and(|(sid, g)| sid == &session_id && *g == generation);
                if !matches {
                    return;
                }
                self.pulls_expected = None;
                self.pull_discovery_enabled = discovery_enabled;
                self.pull_origin = origin;
                self.pull_branch = branch;
                self.pull_discovery_outcome = discovery_outcome;
                // Deduplicate strictly by normalized PullKey preserving earliest first_seq.
                let mut existing_meta: std::collections::HashMap<
                    (String, String, u64),
                    zeal_protocol::PullRecord,
                > = self
                    .pulls
                    .drain(..)
                    .map(|r| (r.link.key.identity_key(), r))
                    .collect();
                let mut deduped = Vec::new();
                let mut seen = std::collections::HashSet::new();
                for mut rec in pulls {
                    let id = rec.link.key.identity_key();
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    rec.url = rec.link.key.canonical_url();
                    if let Some(prev) = existing_meta.remove(&id) {
                        rec.link.first_seq = rec.link.first_seq.min(prev.link.first_seq);
                        if rec.metadata.is_none()
                            && let Some(mut m) = prev.metadata
                        {
                            m.stale = true;
                            rec.metadata = Some(m);
                        }
                    }
                    deduped.push(rec);
                }
                deduped.sort_by_key(|r| (r.link.first_seq, r.link.key.number));
                self.pulls = deduped;
                self.pull_suggestions = suggestions;
                if self.link_pr_open {
                    self.refresh_link_pr_preview();
                }
                self.sync_active_review_with_pulls();
            }
            ServerEvent::SessionPullsUpdated {
                session_id,
                links,
                discovery_enabled,
            } => {
                if self.active_session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                self.pull_discovery_enabled = discovery_enabled;
                self.merge_pull_links(links);
                self.sync_active_review_with_pulls();
            }
            ServerEvent::GitPreferences {
                workspace_root,
                worktrees,
                origin,
                repos,
            } => {
                self.settings.apply_git_preferences(
                    &workspace_root,
                    GitPreferences {
                        worktrees,
                        origin,
                        repos,
                    },
                );
            }
            ServerEvent::RepoPullDiscoveryUpdated { repos } => {
                self.apply_repo_pull_discovery(repos);
            }
            ServerEvent::GitHubAccounts { accounts, error } => {
                self.settings.github_accounts = accounts;
                self.settings.github_error = error;
                self.settings.github_saving = false;
                self.sync_active_review_with_accounts();
            }
            ServerEvent::PullTab { request_id, page } => {
                if let Some(tab) = self
                    .right_pane
                    .pull_tabs
                    .values_mut()
                    .find(|tab| tab.request_id == request_id)
                {
                    if tab.section == zeal_protocol::PullTabSection::Summary
                        && let Ok(zeal_protocol::PullTabPage::Summary(summary)) = &page
                    {
                        tab.summary = Some(summary.clone());
                    }
                    tab.page = Some(page);
                }
            }
            ServerEvent::PullReviewDetails {
                request_id: _,
                generation,
                target,
                resolved_head_sha,
                section,
                checks,
                discussion,
                failure,
                message,
                safe_url,
                fetched_at_unix,
            } => {
                self.apply_pull_review_details(
                    generation,
                    target,
                    resolved_head_sha,
                    section,
                    checks.map(|b| *b),
                    discussion.map(|b| *b),
                    failure,
                    message,
                    safe_url,
                    fetched_at_unix,
                );
            }
            ServerEvent::PullJobLogExcerpt {
                request_id: _,
                generation,
                target,
                head_sha,
                job_id,
                excerpt,
                failure,
                message,
                safe_url,
            } => {
                self.apply_pull_job_log_excerpt(
                    generation,
                    target,
                    head_sha,
                    job_id,
                    excerpt.map(|b| *b),
                    failure,
                    message,
                    safe_url,
                );
            }
            ServerEvent::ReviewFeedbackPreview {
                request_id,
                preview,
                error,
            } => {
                self.apply_review_feedback_preview(request_id, preview.map(|b| *b), error);
            }
            ServerEvent::ReviewFeedbackSent {
                preview_id,
                sent,
                error,
            } => {
                self.apply_review_feedback_sent(preview_id, sent, error);
            }
            ServerEvent::PullDraftBuilt {
                request_id,
                session_id,
                draft,
                error,
            } => {
                self.apply_pull_draft_built(request_id, session_id, draft.map(|b| *b), error);
            }
            ServerEvent::PullMutationPrepared {
                request_id,
                preview,
                error,
            } => {
                self.apply_pull_mutation_prepared(request_id, preview.map(|b| *b), error);
            }
            ServerEvent::PullMutationCancelled {
                preview_id,
                cancelled,
            } => {
                self.apply_pull_mutation_cancelled(preview_id, cancelled);
            }
            ServerEvent::PullMutationResult {
                preview_id,
                request_id,
                outcome,
            } => {
                self.apply_pull_mutation_result(preview_id, request_id, outcome);
            }
            ServerEvent::DaemonStopping { reason } => self.daemon_stopping = Some(reason),
            ServerEvent::BrowserInfo { .. }
            | ServerEvent::TerminalInfo { .. }
            | ServerEvent::BrowserHistory { .. } => {}
        }
        if self.blocks.len() < self.block_seqs.len() {
            self.block_seqs.truncate(self.blocks.len());
        } else {
            while self.block_seqs.len() < self.blocks.len() {
                self.block_seqs.push(event_seq);
            }
        }
        if blocks_before == 0 && self.blocks.is_empty() && self.block_seqs.is_empty() {
            // Keeps invariants clean when non-transcript events arrive.
        }
    }

    /// The sequence and text of the reply that is still arriving.
    fn live_reply(&self) -> Option<(u64, &str)> {
        match self.blocks.last() {
            Some(ChatBlock::Assistant {
                markdown,
                thinking,
                streaming: true,
                ..
            }) if self.streaming => Some((
                self.block_seqs.last().copied().unwrap_or(0),
                if self.thinking_started_at.is_some() {
                    thinking.as_str()
                } else {
                    markdown.as_str()
                },
            )),
            _ => None,
        }
    }

    /// Reveals more of the streaming reply. Returns `true` while received text is
    /// still hidden, so the view asks for another frame.
    pub fn advance_reply_reveal(&mut self, now: Instant) -> bool {
        let instant = self.replaying || self.appearance.reduced_motion;
        let next = self.live_reply().map(|(seq, markdown)| {
            let len = markdown.len();
            let (shown, at) = match self.reply_reveal {
                Some(reveal) if reveal.seq == seq => (reveal.shown.min(len), reveal.at),
                _ => (0, now),
            };
            // A reply's first frame counts as one display refresh.
            let dt = match now.saturating_duration_since(at).as_secs_f32() {
                dt if dt > 0.0 => dt.min(REVEAL_MAX_STEP_SECS),
                _ => 0.016,
            };
            let backlog = (len - shown) as f32;
            let step = (backlog * (1.0 - (-dt / REVEAL_CATCH_UP_SECS).exp()))
                .max(REVEAL_MIN_BYTES_PER_SEC * dt)
                .ceil() as usize;
            let mut end = if instant { len } else { len.min(shown + step) };
            // Never split a grapheme cluster.
            while !markdown.is_char_boundary(end) {
                end += 1;
            }
            let mut cursor = GraphemeCursor::new(end, len, true);
            if !matches!(cursor.is_boundary(markdown, 0), Ok(true)) {
                end = cursor
                    .next_boundary(markdown, 0)
                    .ok()
                    .flatten()
                    .unwrap_or(len);
            }
            (
                ReplyReveal {
                    seq,
                    shown: end,
                    at: now,
                },
                end < len,
            )
        });
        self.reply_reveal = next.map(|(reveal, _)| reveal);
        next.is_some_and(|(_, pending)| pending)
    }

    /// The part of the assistant text at `idx` to draw. Every reply that is not
    /// arriving right now is shown in full.
    #[must_use]
    pub fn shown_reply<'a>(&self, idx: usize, markdown: &'a str) -> &'a str {
        match (self.reply_reveal, self.live_reply()) {
            (Some(reveal), Some((seq, _)))
                if idx + 1 == self.blocks.len()
                    && reveal.seq == seq
                    && !self.appearance.reduced_motion =>
            {
                markdown.get(..reveal.shown).unwrap_or(markdown)
            }
            _ => markdown,
        }
    }

    fn finish_thinking(&mut self) {
        if let Some(start) = self.thinking_started_at.take() {
            self.reply_reveal = None;
            if !self.replaying
                && let Some(&seq) = self.block_seqs.last()
            {
                self.thinking_durations
                    .insert(seq, start.elapsed().as_secs());
            }
        }
    }

    fn finish_streaming_assistant(&mut self) {
        self.finish_thinking();
        if let Some(ChatBlock::Assistant { streaming, .. }) = self.blocks.last_mut() {
            *streaming = false;
        }
    }

    fn finalize_orphan_running_tools(&mut self, fallback_status: zeal_protocol::ToolCallStatus) {
        for block in &mut self.blocks {
            if let ChatBlock::ToolGroup(group) = block {
                for item in &mut group.items {
                    if item.status == zeal_protocol::ToolCallStatus::Running {
                        item.status = fallback_status;
                    }
                }
            }
        }
    }

    fn clear_tool_loading_flags(&mut self) {
        for block in &mut self.blocks {
            if let ChatBlock::ToolGroup(group) = block {
                for item in &mut group.items {
                    item.loading_more = false;
                }
            }
        }
    }

    fn find_tool_item_mut(&mut self, call_id: &str) -> Option<&mut ToolActivityItem> {
        for block in self.blocks.iter_mut().rev() {
            if let ChatBlock::ToolGroup(group) = block
                && let Some(item) = group.items.iter_mut().rev().find(|i| i.call_id == call_id)
            {
                return Some(item);
            }
        }
        None
    }
}

fn append_bounded(buf: &mut String, chunk: &str, max_bytes: usize) {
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
    buf.push_str("\n…[output truncated]");
}

pub(crate) fn workspace_cache_key(path: &str) -> String {
    let norm = path.replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(windows) {
        norm.to_ascii_lowercase()
    } else {
        norm
    }
}

fn same_workspace(a: &str, b: &str) -> bool {
    workspace_cache_key(a) == workspace_cache_key(b)
}

/// Finds a trailing `@query` token at the end of `input`, rejecting email-like
/// contexts where `@` is immediately preceded by a non-boundary character.
/// Returns `(at_byte_index, query_byte_start, query_slice)`.
fn trailing_mention_span(input: &str) -> Option<(usize, usize, &str)> {
    let mut last_at = None;
    for (idx, ch) in input.char_indices() {
        if ch == '@' {
            last_at = Some(idx);
        } else if ch.is_whitespace() {
            last_at = None;
        }
    }
    let at_idx = last_at?;
    if at_idx > 0 {
        let prev = input[..at_idx].chars().next_back()?;
        if !(prev.is_whitespace() || matches!(prev, '(' | '[' | '{' | '"' | '\'' | '`')) {
            return None;
        }
    }
    let query_start = at_idx + '@'.len_utf8();
    let query = &input[query_start..];
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    Some((at_idx, query_start, query))
}
