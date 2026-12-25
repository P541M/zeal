//! Headless-testable UI state reducer for `zeal-gui`.

use crate::theme::{SurfaceStyle, ThemeMode};
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckoutMode, EventEnvelope, MentionSuggestion, PermissionDecision,
    ServerEvent, SessionSearchMatch, SessionSummary, WorkspaceTrustState,
};

/// Default context window budget assumed by the composer gauge ring before
/// per-model metadata arrives from the daemon.
const DEFAULT_CONTEXT_WINDOW_TOKENS: u64 = 200_000;

/// Visual category badge for a tool activity row inside a collapsible group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolRowKind {
    Read,
    Search,
    Run,
    Plugin,
    Subagent,
    Other,
}

impl ToolRowKind {
    /// Classifies a tool name reported by a backend into a compact row kind.
    #[must_use]
    pub fn from_tool_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.contains("read") || lower.contains("view") || lower.contains("outline") {
            Self::Read
        } else if lower.contains("search")
            || lower.contains("grep")
            || lower.contains("glob")
            || lower.contains("list_files")
            || lower.contains("find")
            || lower.contains("symbol")
        {
            Self::Search
        } else if lower.contains("bash")
            || lower.contains("shell")
            || lower.contains("exec")
            || lower.contains("command")
            || lower.contains("run")
            || lower.contains("terminal")
        {
            Self::Run
        } else if lower.starts_with("mcp__") || lower.contains("plugin") {
            Self::Plugin
        } else if lower.contains("agent") || lower.contains("subagent") || lower.contains("task") {
            Self::Subagent
        } else {
            Self::Other
        }
    }

    /// Short pill label rendered next to the tool activity row.
    #[must_use]
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Search => "Search",
            Self::Run => "Run",
            Self::Plugin => "Plugin",
            Self::Subagent => "Subagent",
            Self::Other => "Tool",
        }
    }
}

/// One tool execution row grouped inside a [`ToolActivityGroup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityItem {
    pub call_id: String,
    pub kind: ToolRowKind,
    pub tool_name: String,
    pub summary: String,
    pub output: String,
    pub completed: bool,
    pub is_error: bool,
}

/// Contiguous run of tool calls that stays expanded during execution and
/// auto-folds once assistant text streams cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityGroup {
    pub items: Vec<ToolActivityItem>,
    pub expanded: bool,
}

impl ToolActivityGroup {
    /// Human-readable summary shown in the collapsed disclosure header, e.g.
    /// `"Ran 1 command · read 2 files"`.
    #[must_use]
    pub fn summary_label(&self) -> String {
        let mut ran = 0usize;
        let mut read = 0usize;
        let mut searched = 0usize;
        let mut plugins = 0usize;
        let mut subagents = 0usize;
        let mut other = 0usize;

        for item in &self.items {
            match item.kind {
                ToolRowKind::Run => ran += 1,
                ToolRowKind::Read => read += 1,
                ToolRowKind::Search => searched += 1,
                ToolRowKind::Plugin => plugins += 1,
                ToolRowKind::Subagent => subagents += 1,
                ToolRowKind::Other => other += 1,
            }
        }

        let mut parts = Vec::new();
        if ran > 0 {
            let noun = if ran == 1 { "command" } else { "commands" };
            parts.push(format!("Ran {ran} {noun}"));
        }
        if read > 0 {
            let noun = if read == 1 { "file" } else { "files" };
            parts.push(format!("read {read} {noun}"));
        }
        if searched > 0 {
            let noun = if searched == 1 { "search" } else { "searches" };
            parts.push(format!("{searched} {noun}"));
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

        if parts.is_empty() {
            "Tool activity".to_string()
        } else {
            parts.join(" · ")
        }
    }

    /// Returns `true` if any item inside this group ended in error.
    #[must_use]
    pub fn has_error(&self) -> bool {
        self.items.iter().any(|item| item.is_error)
    }
}

/// Top-level renderable block in the centered ~720px chat canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatBlock {
    User(String),
    Assistant {
        thinking: String,
        markdown: String,
        streaming: bool,
    },
    ToolGroup(ToolActivityGroup),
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
}

/// Repo-local workspace trust banner state (D19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTrustBanner {
    pub workspace_root: String,
    pub state: WorkspaceTrustState,
    pub bundle_sha256: Option<String>,
    pub notices: Vec<String>,
}

impl WorkspaceTrustBanner {
    /// Returns `true` when the workspace is restricted to Plan mode until trusted.
    #[must_use]
    pub const fn is_restricted(&self) -> bool {
        self.state.is_restricted()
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

/// Compact token usage state powering the composer `◔` context window gauge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextGauge {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_micros: u64,
    pub window_tokens: u64,
}

impl Default for ContextGauge {
    fn default() -> Self {
        Self {
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
            cost_micros: 0,
            window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
        }
    }
}

impl ContextGauge {
    /// Clamped fraction in `0.0..=1.0` representing context window fill.
    #[must_use]
    pub fn fill_fraction(&self) -> f32 {
        if self.window_tokens == 0 {
            return 0.0;
        }
        let used = self.input_tokens.saturating_add(self.output_tokens);
        ((used as f64) / (self.window_tokens as f64)).clamp(0.0, 1.0) as f32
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

/// Complete pure UI state for the Phase 4A GPUI desktop shell.
#[derive(Debug, Clone, PartialEq)]
pub struct GuiState {
    pub workspace_root: String,
    pub workspace_info: Option<WorkspaceInfoState>,
    pub active_session_id: Option<String>,
    pub session_title: String,
    pub sessions: Vec<SessionSummary>,
    pub back_stack: Vec<String>,
    pub forward_stack: Vec<String>,
    pub active_backend: BackendKind,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub autonomy_mode: AutonomyMode,
    pub checkout_mode: CheckoutMode,
    pub blocks: Vec<ChatBlock>,
    pub streaming: bool,
    pub pending_approval: Option<PendingApproval>,
    pub trust_banner: Option<WorkspaceTrustBanner>,
    pub context_gauge: ContextGauge,
    pub composer_text: String,
    pub mention_suggestions: Vec<MentionSuggestion>,
    pub mention_selected: usize,
    pub mention_query_in_flight: Option<String>,
    pub slash_open: bool,
    pub search_open: bool,
    pub search_query: String,
    pub search_results: Vec<SessionSearchMatch>,
    pub search_selected: usize,
    pub left_pane_open: bool,
    pub right_pane_open: bool,
    pub theme_mode: ThemeMode,
    pub surface_style: SurfaceStyle,
    pub last_seq: u64,
    pub replaying: bool,
    pub status_message: Option<String>,
}

impl GuiState {
    /// Initializes a fresh launchpad state for `workspace_root`.
    #[must_use]
    pub fn new(workspace_root: String) -> Self {
        Self {
            workspace_root,
            workspace_info: None,
            active_session_id: None,
            session_title: "New chat".to_string(),
            sessions: Vec::new(),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            autonomy_mode: AutonomyMode::Supervised,
            checkout_mode: CheckoutMode::Local,
            blocks: Vec::new(),
            streaming: false,
            pending_approval: None,
            trust_banner: None,
            context_gauge: ContextGauge::default(),
            composer_text: String::new(),
            mention_suggestions: Vec::new(),
            mention_selected: 0,
            mention_query_in_flight: None,
            slash_open: false,
            search_open: false,
            search_query: String::new(),
            search_results: Vec::new(),
            search_selected: 0,
            left_pane_open: false,
            right_pane_open: false,
            theme_mode: ThemeMode::Dark,
            surface_style: SurfaceStyle::Solid,
            last_seq: 0,
            replaying: false,
            status_message: None,
        }
    }

    /// Returns `true` while the conversation has no blocks and the centered
    /// launchpad canvas should be shown.
    #[must_use]
    pub fn is_launchpad(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Switches the active session and records history for `←` / `→` buttons.
    pub fn select_session(&mut self, session_id: String) {
        if self.active_session_id.as_deref() == Some(session_id.as_str()) {
            return;
        }
        if let Some(current) = self.active_session_id.take() {
            self.back_stack.push(current);
        }
        self.forward_stack.clear();
        self.reset_for_session(session_id);
    }

    /// Navigates to the previous session in `back_stack`, returning its ID.
    pub fn navigate_back(&mut self) -> Option<String> {
        let prev = self.back_stack.pop()?;
        if let Some(current) = self.active_session_id.take() {
            self.forward_stack.push(current);
        }
        self.reset_for_session(prev.clone());
        Some(prev)
    }

    /// Navigates to the next session in `forward_stack`, returning its ID.
    pub fn navigate_forward(&mut self) -> Option<String> {
        let next = self.forward_stack.pop()?;
        if let Some(current) = self.active_session_id.take() {
            self.back_stack.push(current);
        }
        self.reset_for_session(next.clone());
        Some(next)
    }

    fn reset_for_session(&mut self, session_id: String) {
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
            self.autonomy_mode = summary.autonomy_mode;
            self.workspace_root = summary.workspace_root;
        } else {
            self.session_title = "Session".to_string();
        }
        self.active_session_id = Some(session_id);
        self.blocks.clear();
        self.streaming = false;
        self.pending_approval = None;
        self.context_gauge = ContextGauge::default();
        self.last_seq = 0;
        self.replaying = true;
        self.status_message = None;
    }

    /// Toggles the disclosure state of the tool activity group at `block_index`.
    pub fn toggle_tool_group(&mut self, block_index: usize) {
        if let Some(ChatBlock::ToolGroup(group)) = self.blocks.get_mut(block_index) {
            group.expanded = !group.expanded;
        }
    }

    /// Toggles the left sidebar pane state.
    pub fn toggle_left_pane(&mut self) {
        self.left_pane_open = !self.left_pane_open;
    }

    /// Toggles the right inspector pane state.
    pub fn toggle_right_pane(&mut self) {
        self.right_pane_open = !self.right_pane_open;
    }

    /// Updates the active theme polarity and surface style.
    pub fn set_theme(&mut self, mode: ThemeMode, surface: SurfaceStyle) {
        self.theme_mode = mode;
        self.surface_style = surface;
    }

    /// Updates the preferred checkout mode (`Local` or `Worktree`).
    pub fn set_checkout_mode(&mut self, mode: CheckoutMode) {
        self.checkout_mode = mode;
    }

    /// Returns the active trailing `@` mention query token in `composer_text`,
    /// or `None` if the composer does not end in a valid mention token (e.g. an
    /// email address like `user@example.com`).
    #[must_use]
    pub fn active_mention_prefix(&self) -> Option<&str> {
        let (token_start, _at_idx, query) = trailing_mention_span(&self.composer_text)?;
        let _ = token_start;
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
        self.mention_suggestions.clear();
        self.mention_selected = 0;
        self.mention_query_in_flight = None;
        true
    }

    /// Deterministic event reducer shared across live streaming and session replay.
    pub fn apply_event(&mut self, envelope: EventEnvelope) {
        let is_global = matches!(
            envelope.event,
            ServerEvent::SessionList { .. }
                | ServerEvent::SessionCreated { .. }
                | ServerEvent::SessionSearchResults { .. }
                | ServerEvent::MentionSuggestions { .. }
                | ServerEvent::WorkspaceInfo { .. }
                | ServerEvent::CommandRejected { .. }
        );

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

        match envelope.event {
            ServerEvent::SessionCreated { session_id, title } => {
                if self.active_session_id.as_deref() == Some(session_id.as_str()) {
                    // Replay starts from SessionCreated: reset so replaying matches live state.
                    self.blocks.clear();
                    self.streaming = false;
                    self.pending_approval = None;
                    self.context_gauge = ContextGauge::default();
                } else {
                    self.active_session_id = Some(session_id);
                    self.blocks.clear();
                    self.streaming = false;
                    self.pending_approval = None;
                    self.context_gauge = ContextGauge::default();
                    self.last_seq = envelope.seq;
                }
                if !title.is_empty() {
                    self.session_title = title;
                }
            }
            ServerEvent::SessionUpdated {
                session_id,
                autonomy_mode,
                active_backend,
                model,
                acp_agent,
            } => {
                self.active_session_id = Some(session_id);
                self.autonomy_mode = autonomy_mode;
                self.active_backend = active_backend;
                self.model = model;
                self.acp_agent = acp_agent;
                self.finish_streaming_assistant();
            }
            ServerEvent::SessionList { sessions } => {
                if let Some(active) = self.active_session_id.as_deref()
                    && let Some(s) = sessions.iter().find(|s| s.session_id == active)
                {
                    self.session_title = s.title.clone();
                    self.active_backend = s.active_backend;
                    self.model = s.model.clone();
                    self.acp_agent = s.acp_agent.clone();
                    self.autonomy_mode = s.autonomy_mode;
                }
                self.sessions = sessions;
            }
            ServerEvent::ReplayComplete { last_seq, .. } => {
                self.replaying = false;
                if last_seq > self.last_seq {
                    self.last_seq = last_seq;
                }
            }
            ServerEvent::UserMessage { content } => {
                self.finish_streaming_assistant();
                self.streaming = true;
                self.blocks.push(ChatBlock::User(content));
            }
            ServerEvent::AgentStateChanged { state } => {
                if state == "idle" {
                    self.streaming = false;
                    self.finish_streaming_assistant();
                }
            }
            ServerEvent::ThinkingDelta { text } => {
                self.streaming = true;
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
                        markdown: String::new(),
                        streaming: true,
                    });
                }
            }
            ServerEvent::TokenDelta { text } => {
                self.streaming = true;
                // Auto-fold contiguous tool groups once assistant text resumes without errors.
                self.auto_fold_trailing_tool_groups();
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
                        markdown: text,
                        streaming: true,
                    });
                }
            }
            ServerEvent::ToolCallStarted {
                call_id,
                tool_name,
                input_summary,
            } => {
                self.finish_streaming_assistant();
                let item = ToolActivityItem {
                    call_id,
                    kind: ToolRowKind::from_tool_name(&tool_name),
                    tool_name,
                    summary: input_summary,
                    output: String::new(),
                    completed: false,
                    is_error: false,
                };
                if let Some(ChatBlock::ToolGroup(group)) = self.blocks.last_mut() {
                    group.items.push(item);
                    group.expanded = true;
                } else {
                    self.blocks.push(ChatBlock::ToolGroup(ToolActivityGroup {
                        items: vec![item],
                        expanded: true,
                    }));
                }
            }
            ServerEvent::ToolCallOutput {
                call_id,
                chunk,
                is_error,
            } => {
                if let Some(item) = self.find_tool_item_mut(&call_id) {
                    item.output.push_str(&chunk);
                    if is_error {
                        item.is_error = true;
                    }
                }
            }
            ServerEvent::ToolCallCompleted {
                call_id,
                is_error,
                summary,
            } => {
                if let Some(item) = self.find_tool_item_mut(&call_id) {
                    item.completed = true;
                    item.is_error = item.is_error || is_error;
                    if !summary.is_empty() {
                        item.summary = summary;
                    }
                }
            }
            ServerEvent::PermissionRequested {
                request_id,
                session_id,
                tool_name,
                summary,
                detail,
            } => {
                self.pending_approval = Some(PendingApproval {
                    request_id,
                    session_id,
                    tool_name,
                    summary,
                    detail,
                });
            }
            ServerEvent::PermissionResolved {
                request_id,
                decision,
                ..
            } => {
                if self
                    .pending_approval
                    .as_ref()
                    .is_some_and(|p| p.request_id == request_id)
                {
                    self.pending_approval = None;
                }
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
            } => {
                if let Some(v) = input_tokens {
                    self.context_gauge.input_tokens = v;
                }
                if let Some(v) = cached_tokens {
                    self.context_gauge.cached_tokens = v;
                }
                if let Some(v) = output_tokens {
                    self.context_gauge.output_tokens = v;
                }
                if let Some(v) = cost_micros {
                    self.context_gauge.cost_micros = v;
                }
            }
            ServerEvent::RateLimitHit {
                backend, message, ..
            } => {
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Rate limit ({}): {message}",
                    backend.as_str()
                )));
            }
            ServerEvent::TurnCompleted => {
                self.streaming = false;
                self.finish_streaming_assistant();
                self.auto_fold_trailing_tool_groups();
            }
            ServerEvent::Error { message } => {
                self.streaming = false;
                self.finish_streaming_assistant();
                self.blocks.push(ChatBlock::SystemNotice(message));
            }
            ServerEvent::CommandRejected { reason } => {
                self.status_message = Some(format!("Rejected: {reason}"));
            }
            ServerEvent::WorkspaceTrustStatus {
                workspace_root,
                state,
                bundle_sha256,
                notices,
                ..
            } => {
                self.trust_banner = Some(WorkspaceTrustBanner {
                    workspace_root,
                    state,
                    bundle_sha256,
                    notices,
                });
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
            ServerEvent::SessionSearchResults { matches, .. } => {
                self.search_results = matches;
                self.search_selected = 0;
            }
            ServerEvent::MentionSuggestions { query, items } => {
                if self.active_mention_prefix() == Some(query.as_str()) {
                    self.mention_suggestions = items;
                    self.mention_selected = 0;
                    self.mention_query_in_flight = None;
                }
            }
            ServerEvent::WorkspaceInfo {
                workspace_root,
                hostname,
                git_branch,
                is_git_repo,
            } => {
                self.workspace_info = Some(WorkspaceInfoState {
                    workspace_root,
                    hostname,
                    git_branch,
                    is_git_repo,
                });
            }
            ServerEvent::CheckpointRestored {
                checkpoint_id,
                restored_files,
                deleted_files,
                ..
            } => {
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Rewound to {checkpoint_id} ({restored_files} restored, {deleted_files} deleted)"
                )));
            }
            ServerEvent::HookCompleted {
                stage,
                hook,
                ok,
                detail,
            } => {
                if !ok {
                    self.blocks.push(ChatBlock::SystemNotice(format!(
                        "Hook {hook} ({}) failed: {detail}",
                        stage.as_str()
                    )));
                }
            }
            ServerEvent::VerificationFailed {
                hook,
                attempt,
                max_attempts,
                feedback,
            } => {
                self.blocks.push(ChatBlock::SystemNotice(format!(
                    "Verification '{hook}' failed ({attempt}/{max_attempts}): {feedback}"
                )));
            }
            ServerEvent::ContextCompacted {
                tokens_before,
                tokens_after,
                ..
            } => {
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
            ServerEvent::CheckpointCreated { .. }
            | ServerEvent::CheckpointFailed { .. }
            | ServerEvent::CheckpointList { .. }
            | ServerEvent::WorktreeStatusChanged { .. }
            | ServerEvent::WorktreeList { .. }
            | ServerEvent::DiffUpdated { .. }
            | ServerEvent::WorktreeMerged { .. }
            | ServerEvent::ProviderHealthUpdated { .. }
            | ServerEvent::ContextTainted { .. }
            | ServerEvent::PinnedContext { .. }
            | ServerEvent::MemoryList { .. }
            | ServerEvent::MemoryChanged { .. }
            | ServerEvent::UsageReport { .. }
            | ServerEvent::ContextAttached { .. }
            | ServerEvent::SideChatQuestion { .. }
            | ServerEvent::SideChatAnswer { .. }
            | ServerEvent::SideChatPromoted { .. }
            | ServerEvent::ExtensionList { .. }
            | ServerEvent::SubagentUpdated { .. }
            | ServerEvent::TaskQueueUpdated { .. }
            | ServerEvent::CrossReviewCompleted { .. } => {}
        }
    }

    fn finish_streaming_assistant(&mut self) {
        if let Some(ChatBlock::Assistant { streaming, .. }) = self.blocks.last_mut() {
            *streaming = false;
        }
    }

    fn auto_fold_trailing_tool_groups(&mut self) {
        for block in self.blocks.iter_mut().rev() {
            match block {
                ChatBlock::ToolGroup(group) => {
                    if !group.has_error() {
                        group.expanded = false;
                    }
                    break;
                }
                ChatBlock::Assistant { .. } => continue,
                _ => break,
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
