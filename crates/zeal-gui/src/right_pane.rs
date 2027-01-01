//! Pure headless-testable state models for the Left and Right Mission Control panes.

use crate::actions::{reveal_with_tabs, sanitize_single_line, wrap_columns};
use crate::browser_model::BrowserView;
use crate::terminal_model::TerminalScreen;
use gpui::SharedString;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use zeal_core::config::FilesConfig;
use zeal_protocol::{
    BranchComparison, ChangeAttribution, ChangeFileKind, CheckoutMode, CheckpointSummary,
    ClientCommand, CrossReviewSummary, DiffHunk, DiffLine, DiffLineKind, FileDiff, FileDiffStatus,
    ProviderHealthEntry, ReviewFinding, ReviewSeverity, SessionChangeEntry, SessionChangesStatus,
    SessionCheckoutIdentity, SessionSummary, SideChatTarget, SubagentStatus, SubagentSummary,
    TaskStatus, TaskSummary, WorkspaceFileEntry,
};

/// Lines of a file that are requested at once.
pub const FILE_PAGE_LINES: usize = 800;

/// Most entries that the daemon returns for a directory.
pub const MAX_LISTED_ENTRIES: usize = 1000;

/// Terminal output shown at once; the rest waits for
/// [`RightPaneState::process_queued_output`].
const TERMINAL_OUTPUT_AT_ONCE: usize = 2048;

const DEFAULT_TERMINAL_ROWS: u16 = 24;
const DEFAULT_TERMINAL_COLS: u16 = 80;

/// Active tab inside the collapsible Right Pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum RightPaneTab {
    #[default]
    SideChat,
    Diffs,
    Files,
    Checkpoints,
    Pull,
    Terminal,
    Browser,
}

impl RightPaneTab {
    /// Returns `true` for tool kinds that support multiple simultaneous tabs.
    #[must_use]
    pub const fn allows_multiple(self) -> bool {
        matches!(
            self,
            Self::Terminal | Self::SideChat | Self::Files | Self::Diffs | Self::Pull
        )
    }
}

/// Canonical display and keyboard shortcut order for the compact right-pane tool chooser.
pub const RIGHT_PANE_TOOL_ORDER: [RightPaneTab; 6] = [
    RightPaneTab::Diffs,
    RightPaneTab::Files,
    RightPaneTab::Terminal,
    RightPaneTab::Browser,
    RightPaneTab::SideChat,
    RightPaneTab::Checkpoints,
];

/// Trigger button that opened the compact right-pane tool chooser popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolChooserAnchor {
    TitlebarButton,
    RightPanePlusButton,
}

/// Pure open/selection state for the compact right-pane tool chooser popover.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolChooserState {
    pub open: bool,
    pub anchor: Option<ToolChooserAnchor>,
    pub selected_index: usize,
}

impl ToolChooserState {
    /// Opens the chooser anchored to `anchor` with the first tool selected.
    pub fn open(&mut self, anchor: ToolChooserAnchor) {
        self.open = true;
        self.anchor = Some(anchor);
        self.selected_index = 0;
    }

    /// Closes the chooser if open, returning whether state changed.
    pub fn close(&mut self) -> bool {
        if self.open {
            self.open = false;
            self.anchor = None;
            self.selected_index = 0;
            true
        } else {
            false
        }
    }

    /// Moves the selection by `delta`, wrapping around `RIGHT_PANE_TOOL_ORDER`.
    pub fn move_selection(&mut self, delta: isize) {
        let len = RIGHT_PANE_TOOL_ORDER.len() as isize;
        let next = (self.selected_index as isize + delta).rem_euclid(len);
        self.selected_index = next as usize;
    }

    /// Selects the first tool in the chooser.
    pub fn select_first(&mut self) {
        self.selected_index = 0;
    }

    /// Selects the last tool in the chooser.
    pub fn select_last(&mut self) {
        self.selected_index = RIGHT_PANE_TOOL_ORDER.len().saturating_sub(1);
    }

    /// Returns the currently highlighted tool tab.
    #[must_use]
    pub fn selected_tab(&self) -> RightPaneTab {
        RIGHT_PANE_TOOL_ORDER[self.selected_index.min(RIGHT_PANE_TOOL_ORDER.len() - 1)]
    }

    /// Maps shortcut digit keys `"1"`..=`"6"` to the matching tool tab.
    #[must_use]
    pub fn tab_for_shortcut_digit(key: &str) -> Option<RightPaneTab> {
        match key {
            "1" => Some(RIGHT_PANE_TOOL_ORDER[0]),
            "2" => Some(RIGHT_PANE_TOOL_ORDER[1]),
            "3" => Some(RIGHT_PANE_TOOL_ORDER[2]),
            "4" => Some(RIGHT_PANE_TOOL_ORDER[3]),
            "5" => Some(RIGHT_PANE_TOOL_ORDER[4]),
            "6" => Some(RIGHT_PANE_TOOL_ORDER[5]),
            _ => None,
        }
    }
}

/// Default width (logical px) of the compact right-pane tool chooser popover.
pub const TOOL_CHOOSER_WIDTH_PX: f32 = 216.0;
/// Minimum margin (logical px) between the tool chooser popover and viewport edges.
pub const TOOL_CHOOSER_MARGIN_PX: f32 = 8.0;

/// Computed position and width (logical px) for the tool chooser popover.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolChooserLayout {
    pub left: f32,
    pub top: f32,
    pub width: f32,
}

/// Computes a viewport-clamped position for the compact right-pane tool chooser.
///
/// `anchor_rect` is `(left, top, right, bottom)` in window pixels.
#[must_use]
pub fn compute_tool_chooser_layout(
    anchor_rect: Option<(f32, f32, f32, f32)>,
    viewport_w: f32,
    viewport_h: f32,
    titlebar_h: f32,
    show_window_controls: bool,
    compact_density: bool,
) -> ToolChooserLayout {
    let width = TOOL_CHOOSER_WIDTH_PX.min((viewport_w - TOOL_CHOOSER_MARGIN_PX * 2.0).max(160.0));
    let row_h = if compact_density { 28.0 } else { 30.0 };
    let popover_h = 12.0 + 6.0 * row_h + 5.0 * 2.0;
    let (preferred_left, preferred_top) = if let Some((_, _, right, bottom)) = anchor_rect {
        (right - width, bottom + 6.0)
    } else {
        let fallback_right_inset = if show_window_controls { 114.0 } else { 12.0 };
        (viewport_w - fallback_right_inset - width, titlebar_h + 6.0)
    };
    let max_left = (viewport_w - width - TOOL_CHOOSER_MARGIN_PX).max(TOOL_CHOOSER_MARGIN_PX);
    let max_top = (viewport_h - popover_h - TOOL_CHOOSER_MARGIN_PX).max(TOOL_CHOOSER_MARGIN_PX);
    ToolChooserLayout {
        left: preferred_left.clamp(TOOL_CHOOSER_MARGIN_PX, max_left),
        top: preferred_top.clamp(TOOL_CHOOSER_MARGIN_PX, max_top),
        width,
    }
}

/// One open tab instance inside the Right Pane's tab strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RightPaneTabEntry {
    pub id: u64,
    pub kind: RightPaneTab,
    /// 1-based instance number among tabs of the same `kind`.
    pub instance: u32,
}

/// Snapshot of the Right Pane's visible tab/launcher/split selection for clean return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RightPaneViewSnapshot {
    pub active_tab_id: Option<u64>,
    pub active_tab: RightPaneTab,
    pub launcher_open: bool,
    pub split_pair: Option<(u64, u64)>,
    pub single_view_preference: bool,
}

/// One question/answer exchange inside the Side Chat tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideChatEntry {
    pub question_seq: u64,
    pub question: String,
    pub answer: Option<Result<String, String>>,
    pub promoted: bool,
}

/// Generates a collision-resistant thread identifier for a Side Chat tab.
#[must_use]
pub fn new_side_thread_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u64(seq);
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u32(pid);
    format!("side-{pid}-{seq}-{:016x}{:016x}", h1.finish(), h2.finish())
}

/// Maximum allowed character length for a quoted message excerpt in Side Chat.
pub const MAX_SIDE_QUOTE_CHARS: usize = 8_000;

/// Maximum combined character length for a Side Chat question plus its quote.
pub const MAX_SIDE_COMBINED_CHARS: usize = 24_000;

/// Pure state for the Side Chat tab (mirrors `zeal-tui`'s `SideChatView`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SideChatPanelState {
    /// Collision-resistant thread ID (`None` = legacy default thread).
    pub thread_id: Option<String>,
    pub entries: Vec<SideChatEntry>,
    /// Unsent composer text owned by this tab instance.
    pub draft: String,
    /// Local files/images attached to this tab's unsent draft.
    pub attachments: Vec<crate::state::AttachedFile>,
    /// Optional removable quoted excerpt from a main chat message.
    pub quote: Option<String>,
    /// Main chat message sequence this side chat was opened from.
    pub source_seq: Option<u64>,
    /// Originating session ID for `source_seq`, so switching conversations never jumps to an unrelated message.
    pub source_session_id: Option<String>,
    /// Calm inline explanation shown when "Back to source" cannot reveal the quoted message.
    pub source_notice: Option<String>,
    /// Per-thread model and reasoning override (`None` follows the default until pinned).
    pub target: Option<SideChatTarget>,
    /// True between emitting a send command and receiving its question event.
    pub pending_send: bool,
    /// Draft and attachments of a question that has been sent but not yet confirmed by an event.
    unconfirmed: Option<(String, Vec<crate::state::AttachedFile>)>,
    /// When the latest question arrived; anchors its thinking animation.
    pub asked_at: Option<std::time::Instant>,
    /// Preserved scroll position for this tab's transcript.
    pub scroll_offset: u32,
}

impl SideChatPanelState {
    /// Creates a fresh Side Chat tab state with a unique thread identifier.
    #[must_use]
    pub fn new_thread(thread_id: String) -> Self {
        Self {
            thread_id: Some(thread_id),
            ..Self::default()
        }
    }

    /// Clears all entries before a replay. Keeps this thread's target and gives an
    /// unconfirmed question back, because it may never have arrived.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.restore_unconfirmed();
    }

    /// Ends a pending send and puts its draft and attachments back where those are empty.
    fn restore_unconfirmed(&mut self) {
        self.pending_send = false;
        if let Some((draft, attachments)) = self.unconfirmed.take() {
            if self.draft.is_empty() {
                self.draft = draft;
            }
            if self.attachments.is_empty() {
                self.attachments = attachments;
            }
        }
    }

    /// Clears transcript, draft, attachments, quote, target, and pending state for a session switch.
    pub fn reset_for_session(&mut self) {
        self.entries.clear();
        self.draft.clear();
        self.attachments.clear();
        self.quote = None;
        self.source_seq = None;
        self.source_session_id = None;
        self.source_notice = None;
        self.target = None;
        self.pending_send = false;
        self.unconfirmed = None;
        self.scroll_offset = 0;
        if self.thread_id.is_some() {
            self.thread_id = Some(new_side_thread_id());
        }
    }

    /// Appends a local file attachment to this tab, deduplicating by path.
    pub fn attach_files(&mut self, paths: Vec<std::path::PathBuf>) {
        for path in paths {
            if !self.attachments.iter().any(|f| f.path == path) {
                self.attachments
                    .push(crate::state::AttachedFile::from_path(path));
            }
        }
    }

    /// Removes the attachment at `index` if present.
    pub fn remove_attachment(&mut self, index: usize) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
        }
    }

    /// Records a side chat question; clears prior entries when `fresh` is true.
    pub fn push_question(&mut self, seq: u64, content: String, fresh: bool) {
        if fresh {
            self.entries.clear();
        }
        self.pending_send = false;
        self.unconfirmed = None;
        self.asked_at = Some(std::time::Instant::now());
        self.entries.push(SideChatEntry {
            question_seq: seq,
            question: content,
            answer: None,
            promoted: false,
        });
    }

    /// Records an answer or error for an earlier side chat question.
    pub fn apply_answer(&mut self, question_seq: u64, content: String, error: Option<String>) {
        let result = match error {
            Some(err) => Err(err),
            None => Ok(content),
        };
        self.pending_send = false;
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.question_seq == question_seq)
        {
            entry.answer = Some(result);
        } else {
            self.entries.push(SideChatEntry {
                question_seq,
                question: String::new(),
                answer: Some(result),
                promoted: false,
            });
        }
    }

    /// Returns `true` if this state owns `question_seq`.
    #[must_use]
    pub fn owns_question(&self, question_seq: u64) -> bool {
        self.entries.iter().any(|e| e.question_seq == question_seq)
    }

    /// Returns the sequence number of an unanswered question owned by this tab.
    #[must_use]
    pub fn running_question_seq(&self) -> Option<u64> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.answer.is_none())
            .map(|e| e.question_seq)
    }

    /// Marks the matching side chat exchange as promoted to the next main turn.
    pub fn mark_promoted(&mut self, question_seq: u64) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.question_seq == question_seq)
        {
            entry.promoted = true;
        }
    }

    /// Returns `true` while a question in this tab is awaiting an answer.
    #[must_use]
    pub fn is_streaming(&self) -> bool {
        self.pending_send || self.entries.last().is_some_and(|e| e.answer.is_none())
    }

    /// Records that a side chat question was sent and holds the draft until the event arrives.
    pub fn mark_sent(&mut self) {
        self.pending_send = true;
        let draft = std::mem::take(&mut self.draft);
        let attachments = std::mem::take(&mut self.attachments);
        self.unconfirmed = Some((draft, attachments));
    }

    /// Builds a `SendSideChatMessage` command scoped to this tab's thread.
    #[must_use]
    pub fn build_send_command(
        &self,
        session_id: &str,
        content: String,
        fresh: bool,
    ) -> ClientCommand {
        ClientCommand::SendSideChatMessage {
            session_id: session_id.to_string(),
            content,
            fresh,
            thread_id: self.thread_id.clone(),
            quote: self.quote.clone(),
            target: self.target.clone(),
        }
    }

    /// Builds a `CancelSideChat` command targeting this tab's running question.
    #[must_use]
    pub fn build_cancel_command(&self, session_id: &str) -> ClientCommand {
        ClientCommand::CancelSideChat {
            session_id: session_id.to_string(),
            question_seq: self.running_question_seq(),
        }
    }

    /// Builds a `PromoteSideChatToMain` command.
    #[must_use]
    pub fn build_promote_command(
        &self,
        session_id: &str,
        question_seq: Option<u64>,
    ) -> ClientCommand {
        ClientCommand::PromoteSideChatToMain {
            session_id: session_id.to_string(),
            question_seq,
        }
    }
}

type CachedRows<K, T> = Option<(K, Arc<Vec<T>>)>;

/// View state for a session's read-only checkout change summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesViewState {
    Pending {
        message: Option<String>,
    },
    Unavailable {
        reason: String,
    },
    Summary {
        files: Vec<SessionChangeEntry>,
        partial: bool,
    },
}

/// Expanded inline detail fetched on demand for one path in a checkout review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedChangeDetail {
    pub path: String,
    pub file: FileDiff,
    pub old_path: Option<String>,
    pub index_only: bool,
    pub attribution: ChangeAttribution,
}

/// Inline diff of one expanded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDetail {
    Loading,
    Ready(Box<ExpandedChangeDetail>),
    Failed(String),
}

/// A list of changed files, and the ones that are open.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ChangesList {
    pub state: Option<ChangesViewState>,
    pub expanded: BTreeMap<String, FileDetail>,
    /// Files the list has shown, so that opening them by preference happens once.
    seen: HashSet<String>,
    /// Selected diff lines: path, anchor row and end row.
    selected: Option<(String, usize, usize)>,
    /// Monotonic counter bumped on structural changes (not selection changes) to invalidate cached rows.
    revision: u64,
}

impl ChangesList {
    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Clears summary state and any expanded detail.
    pub fn clear(&mut self) {
        self.state = None;
        self.reset_expanded();
    }

    /// Collapses every expanded file while remembering previously seen files
    /// so a refresh does not immediately re-open them when `expand_diffs` is on.
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.selected = None;
        self.bump();
    }

    /// Collapses every expanded file and forgets seen files (used on comparison/mode resets).
    pub(crate) fn reset_expanded(&mut self) {
        self.expanded.clear();
        self.seen.clear();
        self.selected = None;
        self.bump();
    }

    /// Expands `path`. A detail that already arrived stays.
    pub fn focus_path(&mut self, path: &str) {
        self.expanded
            .entry(path.to_string())
            .or_insert(FileDetail::Loading);
        self.bump();
    }

    /// Toggles expansion for `path`. Returns `true` when now expanded and detail should be fetched.
    pub fn toggle_expand(&mut self, path: &str) -> bool {
        let now_open = if self.expanded.remove(path).is_some() {
            self.selected.take_if(|(selected, ..)| selected == path);
            false
        } else {
            self.expanded
                .entry(path.to_string())
                .or_insert(FileDetail::Loading);
            true
        };
        self.bump();
        now_open
    }

    #[must_use]
    pub fn is_expanded(&self, path: &str) -> bool {
        self.expanded.contains_key(path)
    }

    /// Opens files that are listed for the first time, up to
    /// [`MAX_AUTO_EXPANDED_FILES`] open ones. A file the user closed stays closed.
    pub fn open_new_files(&mut self, open: bool) {
        let Some(ChangesViewState::Summary { files, .. }) = &self.state else {
            return;
        };
        let mut changed = false;
        for file in files {
            if self.seen.insert(file.path.clone())
                && open
                && has_inline_diff(file)
                && self.expanded.len() < MAX_AUTO_EXPANDED_FILES
            {
                self.expanded
                    .entry(file.path.clone())
                    .or_insert(FileDetail::Loading);
                changed = true;
            }
        }
        if changed {
            self.bump();
        }
    }

    /// The loaded diff of an expanded file.
    #[must_use]
    pub fn detail(&self, path: &str) -> Option<&ExpandedChangeDetail> {
        match self.expanded.get(path) {
            Some(FileDetail::Ready(detail)) => Some(detail),
            _ => None,
        }
    }

    /// Records why the diff of an expanded file could not be loaded.
    pub fn fail(&mut self, path: &str, reason: String) {
        if let Some(detail) = self.expanded.get_mut(path) {
            *detail = FileDetail::Failed(reason);
            self.bump();
        }
    }

    /// Clears the active line selection.
    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Selects a diff line of `path`, or extends the selection to it.
    pub fn select_line(&mut self, path: &str, row: usize, extend: bool) {
        let anchor = self
            .selected
            .as_ref()
            .filter(|(selected, ..)| extend && selected == path)
            .map_or(row, |(_, anchor, _)| *anchor);
        self.selected = Some((path.to_string(), anchor, row));
    }

    /// Returns `(path, start_row, end_row)` for the active line selection, if any.
    #[must_use]
    pub fn selected_info(&self) -> Option<(&str, usize, usize)> {
        self.selected
            .as_ref()
            .map(|(path, a, b)| (path.as_str(), *a.min(b), *a.max(b)))
    }

    /// Returns the normalized `(start_row, end_row)` selection if it belongs to `path`.
    #[must_use]
    pub fn selected_range_for(&self, path: &str) -> Option<(usize, usize)> {
        self.selected
            .as_ref()
            .filter(|(selected, ..)| selected == path)
            .map(|(_, a, b)| (*a.min(b), *a.max(b)))
    }

    #[must_use]
    pub fn is_line_selected(&self, path: &str, row: usize) -> bool {
        self.selected_range_for(path)
            .is_some_and(|(lo, hi)| row >= lo && row <= hi)
    }

    /// Returns the plain text of the currently selected diff lines, if any.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let (path, a, b) = self.selected.as_ref()?;
        let detail = self.detail(path)?;
        selected_diff_lines_text(&detail.file, *a, *b)
    }

    /// Formats the selected diff lines as a Zeal `@` mention using new-file line numbers.
    #[must_use]
    pub fn selected_mention(&self) -> Option<String> {
        let (path, a, b) = self.selected.as_ref()?;
        let detail = self.detail(path)?;
        selected_diff_lines_mention(&detail.file, *a, *b)
    }

    /// Returns `(file_count, added_lines, removed_lines)` for non-index-only entries.
    #[must_use]
    pub fn totals(&self) -> Option<(usize, u32, u32)> {
        let Some(ChangesViewState::Summary { files, .. }) = self.state.as_ref() else {
            return None;
        };
        let mut count = 0usize;
        let mut added = 0u32;
        let mut removed = 0u32;
        for f in files {
            if f.index_only {
                continue;
            }
            count += 1;
            added = added.saturating_add(f.added_lines.unwrap_or(0));
            removed = removed.saturating_add(f.removed_lines.unwrap_or(0));
        }
        Some((count, added, removed))
    }

    /// Returns the count of `index_only` entries in the active `Summary` state.
    #[must_use]
    pub fn index_only_count(&self) -> usize {
        let Some(ChangesViewState::Summary { files, .. }) = self.state.as_ref() else {
            return 0;
        };
        files.iter().filter(|f| f.index_only).count()
    }

    /// Applies a `SessionChangesStatus` update to this list.
    pub fn apply_status(&mut self, status: SessionChangesStatus) {
        match status {
            SessionChangesStatus::Pending { message } => {
                self.state = Some(ChangesViewState::Pending { message });
                self.reset_expanded();
            }
            SessionChangesStatus::Unavailable { reason } => {
                self.state = Some(ChangesViewState::Unavailable { reason });
                self.reset_expanded();
            }
            SessionChangesStatus::Summary { files, partial } => {
                self.expanded
                    .retain(|path, _| files.iter().any(|f| &f.path == path && has_inline_diff(f)));
                let expanded = &self.expanded;
                self.selected
                    .take_if(|(path, ..)| !expanded.contains_key(path));
                self.state = Some(ChangesViewState::Summary { files, partial });
                self.bump();
            }
            SessionChangesStatus::Detail {
                file,
                old_path,
                index_only,
                attribution,
            } => {
                let path = file.path.clone();
                if let Some(detail) = self.expanded.get_mut(&path) {
                    // A refresh of an unchanged file keeps the selected lines.
                    if !matches!(detail, FileDetail::Ready(shown) if shown.file == file) {
                        self.selected.take_if(|(selected, ..)| *selected == path);
                    }
                    *detail = FileDetail::Ready(Box::new(ExpandedChangeDetail {
                        path,
                        file,
                        old_path,
                        index_only,
                        attribution,
                    }));
                    self.bump();
                }
            }
        }
    }
}

/// Whether a changed file can be opened in the list.
#[must_use]
pub fn has_inline_diff(file: &SessionChangeEntry) -> bool {
    file.unavailable.is_none() && file.kind != ChangeFileKind::Conflicted
}

/// Files that the preference opens by itself. Each one runs a Git diff.
pub const MAX_AUTO_EXPANDED_FILES: usize = 10;

/// Maximum byte length of a single diff line that receives syntax highlighting.
// shortcut: skip syntax highlighting above 8 KiB so huge single lines do not stall frame rendering.
pub const MAX_HIGHLIGHT_LINE_BYTES: usize = 8 * 1024;

/// Returns `true` when `line` is within the syntax-highlighting byte budget.
#[must_use]
pub fn should_highlight_diff_line(line: &str) -> bool {
    line.len() <= MAX_HIGHLIGHT_LINE_BYTES
}

/// One diff line as shown in worktree merge review: tabs expanded and hidden characters
/// (including trailing CR) written out, without cutting long lines.
#[must_use]
pub fn whole_diff_text(content: &str, tab_width: u8) -> String {
    // A carriage return left at the end is part of the change, so it is written out.
    reveal_with_tabs(content.strip_suffix('\n').unwrap_or(content), tab_width)
}

/// One diff line for read-only checkout/branch review: tabs expanded, hidden characters
/// revealed, and trailing line endings stripped, without cutting long lines.
#[must_use]
pub fn review_diff_text(content: &str, tab_width: u8) -> String {
    reveal_with_tabs(content.trim_end_matches(['\r', '\n']), tab_width)
}

/// Which Review list is being rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewListMode {
    WorkingTree,
    Branch,
    Worktree,
}

/// Visual tone for a plain-text notice or file note row in the virtualized Review list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewNoteTone {
    Muted,
    Warning,
}

/// Marks the first and/or last row of an expanded file's code block for rounded corners.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffBlockEdge {
    pub first: bool,
    pub last: bool,
}

/// One uniform-height row in the virtualized Review list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewRow {
    /// Summary-level banner (for example, partial results budget warning), wrapped into rows.
    Notice {
        full_text: String,
        text: String,
        part: usize,
        tone: ReviewNoteTone,
    },
    /// Cross-review finding (unknown file, file-level, or inline on a diff line), wrapped into rows.
    Finding {
        file_path: Option<String>,
        finding: ReviewFinding,
        full_text: String,
        text: String,
        part: usize,
        in_code_block: bool,
        edge: DiffBlockEdge,
    },
    /// Collapsible file header row in Working tree or Branch mode.
    ChangeFile {
        file_idx: usize,
        entry: SessionChangeEntry,
        expanded: bool,
    },
    /// Collapsible file header row in managed Worktree mode.
    WorktreeFile {
        file_idx: usize,
        path: String,
        status: FileDiffStatus,
        added: u32,
        removed: u32,
        total_hunks: usize,
        findings_count: usize,
        expanded: bool,
    },
    /// Secondary file note (rename origin, attribution, loading, error, or empty diff), wrapped into rows.
    FileNote {
        file_path: String,
        full_text: String,
        text: String,
        part: usize,
        tone: ReviewNoteTone,
    },
    /// Hunk header row (`@@ -a,b +c,d @@`), interactive in Worktree mode.
    HunkHeader {
        file_idx: usize,
        file_path: String,
        hunk_idx: usize,
        hunk_id: String,
        text: String,
        interactive: bool,
        edge: DiffBlockEdge,
    },
    /// One displayed diff line, or a wrapped continuation (`part > 0`) of a diff line.
    DiffLine {
        file_idx: usize,
        file_path: String,
        /// 0-based source diff line index across all hunks of `file_path`.
        line_row: usize,
        /// 0-based wrapped continuation segment (`0` is the first line segment).
        part: usize,
        old_line: Option<usize>,
        new_line: Option<usize>,
        kind: DiffLineKind,
        text: SharedString,
        /// Minimum digit width for old/new line number gutters in this file (at least 3).
        gutter_digits: usize,
        edge: DiffBlockEdge,
    },
}

/// Stable identity for preserving scroll position across row rebuilds, including wrapped part index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewScrollAnchor {
    Notice(String, usize),
    UnknownFinding(String, Option<u32>, String, usize),
    FileHeader(String),
    FileNote(String, String, usize),
    HunkHeader(String, String),
    DiffLine(String, usize, usize),
    FileFinding(String, Option<u32>, String, usize),
}

impl ReviewRow {
    fn set_edge_first(&mut self) {
        match self {
            Self::Finding { edge, .. }
            | Self::HunkHeader { edge, .. }
            | Self::DiffLine { edge, .. } => edge.first = true,
            _ => {}
        }
    }

    fn set_edge_last(&mut self) {
        match self {
            Self::Finding { edge, .. }
            | Self::HunkHeader { edge, .. }
            | Self::DiffLine { edge, .. } => edge.last = true,
            _ => {}
        }
    }

    /// Returns the file path associated with this row, if any.
    #[must_use]
    pub fn file_path(&self) -> Option<&str> {
        match self {
            Self::Notice { .. } => None,
            Self::Finding { file_path, .. } => file_path.as_deref(),
            Self::ChangeFile { entry, .. } => Some(&entry.path),
            Self::WorktreeFile { path, .. } => Some(path),
            Self::FileNote { file_path, .. }
            | Self::HunkHeader { file_path, .. }
            | Self::DiffLine { file_path, .. } => Some(file_path),
        }
    }

    /// Returns a stable anchor used to keep the viewport on the same row across rebuilds.
    #[must_use]
    pub fn scroll_anchor(&self) -> ReviewScrollAnchor {
        match self {
            Self::Notice {
                full_text, part, ..
            } => ReviewScrollAnchor::Notice(full_text.clone(), *part),
            Self::Finding {
                file_path: None,
                finding,
                part,
                ..
            } => ReviewScrollAnchor::UnknownFinding(
                finding.file.clone(),
                finding.line,
                finding.comment.clone(),
                *part,
            ),
            Self::Finding {
                file_path: Some(path),
                finding,
                part,
                ..
            } => ReviewScrollAnchor::FileFinding(
                path.clone(),
                finding.line,
                finding.comment.clone(),
                *part,
            ),
            Self::ChangeFile { entry, .. } => ReviewScrollAnchor::FileHeader(entry.path.clone()),
            Self::WorktreeFile { path, .. } => ReviewScrollAnchor::FileHeader(path.clone()),
            Self::FileNote {
                file_path,
                full_text,
                part,
                ..
            } => ReviewScrollAnchor::FileNote(file_path.clone(), full_text.clone(), *part),
            Self::HunkHeader {
                file_path,
                hunk_id,
                text,
                ..
            } => ReviewScrollAnchor::HunkHeader(
                file_path.clone(),
                if hunk_id.is_empty() {
                    text.clone()
                } else {
                    hunk_id.clone()
                },
            ),
            Self::DiffLine {
                file_path,
                line_row,
                part,
                ..
            } => ReviewScrollAnchor::DiffLine(file_path.clone(), *line_row, *part),
        }
    }

    fn closest_part_match(&self, other: &Self) -> Option<(usize, usize)> {
        match (self, other) {
            (
                Self::DiffLine {
                    file_path: p1,
                    line_row: l1,
                    part: old_part,
                    ..
                },
                Self::DiffLine {
                    file_path: p2,
                    line_row: l2,
                    part: new_part,
                    ..
                },
            ) if p1 == p2 && l1 == l2 => Some((*old_part, *new_part)),
            (
                Self::FileNote {
                    file_path: p1,
                    full_text: t1,
                    part: old_part,
                    ..
                },
                Self::FileNote {
                    file_path: p2,
                    full_text: t2,
                    part: new_part,
                    ..
                },
            ) if p1 == p2 && t1 == t2 => Some((*old_part, *new_part)),
            (
                Self::Finding {
                    file_path: p1,
                    finding: f1,
                    part: old_part,
                    ..
                },
                Self::Finding {
                    file_path: p2,
                    finding: f2,
                    part: new_part,
                    ..
                },
            ) if p1 == p2
                && f1.file == f2.file
                && f1.line == f2.line
                && f1.comment == f2.comment =>
            {
                Some((*old_part, *new_part))
            }
            (
                Self::Notice {
                    full_text: t1,
                    part: old_part,
                    ..
                },
                Self::Notice {
                    full_text: t2,
                    part: new_part,
                    ..
                },
            ) if t1 == t2 => Some((*old_part, *new_part)),
            _ => None,
        }
    }
}

/// Cached virtualized rows for the Review list plus precomputed horizontal sizing metadata
/// (populated only in horizontal-scroll mode).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReviewRows {
    pub rows: Vec<ReviewRow>,
    /// Maximum display-column width across unwrapped diff lines (including gutters and sign),
    /// or `None` when wrapped or no diff lines are open.
    pub widest_diff_cols: Option<usize>,
    /// Index of a cheap row (preferring a `HunkHeader`) passed to `with_width_from_item`
    /// so GPUI measures row height and `min_w` without shaping huge diff lines.
    pub measure_row: Option<usize>,
}

/// Finds the new row index corresponding to `old_rows[top_index]` so vertical scroll
/// stays anchored when rows are inserted/removed above the viewport or re-wrapped.
///
/// Matches exact anchor (including wrapped `part`), then falls back to the closest
/// wrapped `part` of the same item, then falls back to the item's file header row.
#[must_use]
pub fn anchored_review_scroll_index(
    old_rows: &[ReviewRow],
    new_rows: &[ReviewRow],
    top_index: usize,
) -> Option<usize> {
    let old_row = old_rows.get(top_index)?;
    let anchor = old_row.scroll_anchor();
    if let Some(pos) = new_rows.iter().position(|r| r.scroll_anchor() == anchor) {
        return Some(pos);
    }
    if let Some((pos, _)) = new_rows
        .iter()
        .enumerate()
        .filter_map(|(idx, r)| {
            old_row
                .closest_part_match(r)
                .map(|(old_p, new_p)| (idx, new_p.abs_diff(old_p)))
        })
        .min_by_key(|(_, diff)| *diff)
    {
        return Some(pos);
    }
    let path = old_row.file_path()?;
    new_rows.iter().position(|r| {
        matches!(r, ReviewRow::ChangeFile { entry, .. } if entry.path == path)
            || matches!(r, ReviewRow::WorktreeFile { path: p, .. } if p == path)
    })
}

fn display_cols(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

fn format_review_finding_text(finding: &ReviewFinding, place: &str) -> String {
    let tag = match finding.severity {
        ReviewSeverity::Critical => "CRITICAL",
        ReviewSeverity::Warning => "WARN",
        ReviewSeverity::Info => "INFO",
    };
    format!(
        "[{tag}] {}{}",
        sanitize_single_line(place),
        sanitize_single_line(&finding.comment)
    )
}

fn change_attribution_note(attribution: ChangeAttribution) -> &'static str {
    match attribution {
        ChangeAttribution::AlreadyChanged => "Already changed",
        ChangeAttribution::ChangedDuringSession => "Changed during session",
        ChangeAttribution::OriginUnknown => "Origin unknown",
    }
}

fn file_gutter_digits(file: &FileDiff) -> usize {
    let last_number = file
        .hunks
        .iter()
        .map(|h| (h.old_start + h.old_lines).max(h.new_start + h.new_lines))
        .max()
        .unwrap_or(0);
    last_number.to_string().len().max(3)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReviewRowsKey {
    mode: ReviewListMode,
    data_rev: u64,
    pane_cols: usize,
    wrap_code: bool,
    tab_width: u8,
    line_numbers: bool,
}

/// The lines of a hunk with their line numbers in the old and the new file.
pub fn numbered_lines(
    hunk: &DiffHunk,
) -> impl Iterator<Item = (Option<usize>, Option<usize>, &DiffLine)> {
    let (mut old, mut new) = (hunk.old_start, hunk.new_start);
    hunk.lines.iter().map(move |line| {
        let numbers = (
            (line.kind != DiffLineKind::Add).then_some(old),
            (line.kind != DiffLineKind::Remove).then_some(new),
        );
        old += usize::from(numbers.0.is_some());
        new += usize::from(numbers.1.is_some());
        (numbers.0, numbers.1, line)
    })
}

/// Counts `(added_lines, removed_lines)` across all hunks of `file`.
#[must_use]
pub fn file_diff_line_counts(file: &FileDiff) -> (u32, u32) {
    let mut added = 0u32;
    let mut removed = 0u32;
    for line in file.hunks.iter().flat_map(|h| &h.lines) {
        match line.kind {
            DiffLineKind::Add => added = added.saturating_add(1),
            DiffLineKind::Remove => removed = removed.saturating_add(1),
            DiffLineKind::Context => {}
        }
    }
    (added, removed)
}

/// Formats a 1-based inclusive line range as a Zeal `@` mention readable by
/// `zeal-core`'s mention resolver (`@path:12-25`, `@path:12`, or
/// `@"path with spaces":12-25`).
#[must_use]
pub fn format_path_line_range_mention(path: &str, start: usize, end: usize) -> Option<String> {
    if path.is_empty() || start == 0 || end < start {
        return None;
    }
    let norm = path.replace('\\', "/");
    if norm.contains(['"', '\n', '\r']) {
        return None;
    }
    let range = if start == end {
        format!("{start}")
    } else {
        format!("{start}-{end}")
    };
    if norm.chars().any(char::is_whitespace) {
        Some(format!("@\"{norm}\":{range}"))
    } else {
        Some(format!("@{norm}:{range}"))
    }
}

/// Returns the plain text of diff lines in the inclusive `start_row..=end_row` range
/// (0-based across all hunks of `file`), joined by `\n`.
#[must_use]
pub fn selected_diff_lines_text(
    file: &FileDiff,
    start_row: usize,
    end_row: usize,
) -> Option<String> {
    let (lo, hi) = (start_row.min(end_row), start_row.max(end_row));
    let lines: Vec<&str> = file
        .hunks
        .iter()
        .flat_map(|h| h.lines.iter())
        .enumerate()
        .skip(lo)
        .take(hi.saturating_sub(lo).saturating_add(1))
        .map(|(_, line)| line.content.trim_end_matches(['\r', '\n']))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Formats the selected diff lines as a Zeal `@` mention using the new-file line numbers
/// spanned by `start_row..=end_row`. Returns `None` when no selected line exists in the new file
/// (for example, pure deletions).
#[must_use]
pub fn selected_diff_lines_mention(
    file: &FileDiff,
    start_row: usize,
    end_row: usize,
) -> Option<String> {
    let (lo, hi) = (start_row.min(end_row), start_row.max(end_row));
    let mut min_new: Option<usize> = None;
    let mut max_new: Option<usize> = None;
    for (_, (_, new_line, _)) in file
        .hunks
        .iter()
        .flat_map(numbered_lines)
        .enumerate()
        .skip(lo)
        .take(hi.saturating_sub(lo).saturating_add(1))
    {
        if let Some(n) = new_line {
            min_new = Some(min_new.map_or(n, |cur| cur.min(n)));
            max_new = Some(max_new.map_or(n, |cur| cur.max(n)));
        }
    }
    format_path_line_range_mention(&file.path, min_new?, max_new?)
}

/// Which ref picker menu is open in Branch review mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchMenuSide {
    Branch,
    Base,
}

/// Open ref picker state inside a Review tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchMenu {
    pub side: BranchMenuSide,
    pub selected_index: usize,
}

/// State for comparing committed branch changes against a base inside a Review tab.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BranchReview {
    pub active: bool,
    /// The user picked the mode in this tab, so the configured one no longer applies.
    pub mode_chosen: bool,
    /// Full ref name, or `None` for the checkout's current `HEAD`.
    pub branch: Option<String>,
    /// Full ref name, or `None` for the configured or the repository's default base.
    pub base: Option<String>,
    pub comparison: Option<BranchComparison>,
    pub list: ChangesList,
    pub menu: Option<BranchMenu>,
    awaiting_summary: Option<u64>,
    /// Requested file diffs, by generation.
    awaiting_detail: HashMap<u64, String>,
}

impl BranchReview {
    /// Clears awaited request generations without discarding displayed results.
    pub fn clear_awaited(&mut self) {
        self.awaiting_summary = None;
        self.awaiting_detail.clear();
    }

    pub(crate) fn expect_summary(&mut self, generation: u64) {
        self.awaiting_summary = Some(generation);
    }

    pub(crate) fn expect_detail(&mut self, generation: u64, path: String) {
        self.awaiting_detail.retain(|_, awaited| *awaited != path);
        self.awaiting_detail.insert(generation, path);
    }

    /// Returns whether this tab is waiting for `generation` (summary or detail).
    #[must_use]
    pub(crate) fn awaits_generation(&self, generation: u64) -> bool {
        self.awaiting_summary == Some(generation) || self.awaiting_detail.contains_key(&generation)
    }

    /// The next open file without a diff, once no other diff request is waiting.
    pub(crate) fn next_unrequested_detail(&self) -> Option<String> {
        if !self.awaiting_detail.is_empty() {
            return None;
        }
        self.list
            .expanded
            .iter()
            .find(|(_, detail)| matches!(detail, FileDetail::Loading))
            .map(|(path, _)| path.clone())
    }

    /// Picks Branch or Working tree mode for this tab.
    pub fn choose_mode(&mut self, branch: bool) {
        self.active = branch;
        self.mode_chosen = true;
        self.menu = None;
    }

    /// Selects a branch ref (`None` = current checkout), clearing the current file list.
    pub fn select_branch(&mut self, branch: Option<String>) {
        self.branch = branch;
        self.menu = None;
        self.list.clear();
        self.awaiting_detail.clear();
    }

    /// Selects a base ref (`None` = repository default), clearing the current file list.
    pub fn select_base(&mut self, base: Option<String>) {
        self.base = base;
        self.menu = None;
        self.list.clear();
        self.awaiting_detail.clear();
    }

    /// Returns the selectable ref options for `side`, starting with `None` (current/default).
    #[must_use]
    pub fn menu_options(&self, _side: BranchMenuSide) -> Vec<Option<String>> {
        let mut opts = vec![None];
        if let Some(cmp) = &self.comparison {
            for b in &cmp.branches {
                opts.push(Some(b.clone()));
            }
        }
        opts
    }

    /// Applies a validated `ServerEvent::BranchChanges` reply if this tab awaited `generation`.
    pub fn apply_reply(
        &mut self,
        generation: u64,
        comparison: BranchComparison,
        status: SessionChangesStatus,
    ) -> bool {
        if let Some(path) = self.awaiting_detail.remove(&generation) {
            match status {
                SessionChangesStatus::Detail { .. } => {
                    self.list.apply_status(status);
                }
                SessionChangesStatus::Unavailable { reason } => {
                    self.list.fail(&path, reason);
                }
                // Left loading, the file would be asked for again and again.
                _ => self.list.fail(&path, "No diff was returned.".to_string()),
            }
            return true;
        }
        if self.awaiting_summary == Some(generation) {
            self.awaiting_summary = None;
            let prev_revisions = self.comparison.as_ref().and_then(|c| c.revisions.as_ref());
            if prev_revisions != comparison.revisions.as_ref() {
                self.list.reset_expanded();
                self.awaiting_detail.clear();
            }
            self.comparison = Some(comparison);
            self.list.apply_status(status);
            return true;
        }
        false
    }
}

/// Pure state for the Diffs & Worktrees tab with inline cross-review findings.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DiffPanelState {
    pub worktree_id: Option<String>,
    pub requested_worktree_id: Option<String>,
    pub files: Vec<FileDiff>,
    pub accepted_hunks: HashSet<String>,
    pub review: Option<CrossReviewSummary>,
    pub last_merge_report: Option<String>,
    /// Latest confirmed checkout identity from `ServerEvent::SessionChanges`.
    pub checkout: Option<SessionCheckoutIdentity>,
    /// Working-tree change list from `ServerEvent::SessionChanges`.
    pub changes: ChangesList,
    /// Committed branch comparison state from `ServerEvent::BranchChanges`.
    pub branch: BranchReview,
    /// The overflow menu of the Review header is open.
    pub header_menu: bool,
    /// Worktree file paths currently expanded in the Review list.
    pub worktree_expanded: HashSet<String>,
    /// Worktree file paths already seen, so auto-opening happens at most once per path.
    worktree_seen: HashSet<String>,
    /// Selected diff lines in worktree mode: path, anchor row and end row.
    worktree_selected: Option<(String, usize, usize)>,
    /// Hunks that were merged, for each worktree. A diff still contains them, because it
    /// always starts at the commit that the worktree was made from.
    merged_hunks: HashMap<String, HashSet<String>>,
    /// The tab's own wrap choice, with the preference it was made against.
    wrap_override: Option<(bool, bool)>,
    /// Monotonic counter bumped on structural worktree list changes to invalidate cached rows.
    worktree_revision: u64,
    /// Cached flattened virtualized rows for the active Review mode.
    review_rows_cache: Option<(ReviewRowsKey, Arc<ReviewRows>)>,
    /// Index of the keyboard-focused interactive row in the virtualized Review list, if any.
    pub focused_row: Option<usize>,
    /// The connection ended, so the diff can be out of date and no requested one arrives.
    outdated: bool,
}

impl DiffPanelState {
    fn bump_worktree(&mut self) {
        self.worktree_revision = self.worktree_revision.wrapping_add(1);
    }

    /// Clears all diff and review state (used on session switch), but remembers merged hunks.
    pub fn reset(&mut self) {
        self.worktree_id = None;
        self.requested_worktree_id = None;
        self.files.clear();
        self.accepted_hunks.clear();
        self.review = None;
        self.last_merge_report = None;
        self.branch = BranchReview::default();
        self.header_menu = false;
        self.reset_worktree_expanded();
        self.reset_session_changes();
        self.review_rows_cache = None;
        self.focused_row = None;
    }

    /// Clears only the `SessionChanges` summary/detail projection and awaited branch requests.
    pub fn reset_session_changes(&mut self) {
        self.checkout = None;
        self.changes.clear();
        self.branch.clear_awaited();
        self.review_rows_cache = None;
        self.focused_row = None;
    }

    /// Focuses and expands a specific changed file path in the Review tab.
    pub fn focus_change_path(&mut self, path: &str) {
        self.changes.focus_path(path);
        if self.files.iter().any(|f| f.path == path) {
            self.worktree_expanded.insert(path.to_string());
            self.bump_worktree();
        }
    }

    /// Returns the active checkout branch name reported by `SessionChanges`.
    #[must_use]
    pub fn visible_branch(&self) -> Option<&str> {
        self.checkout.as_ref().and_then(|c| c.branch.as_deref())
    }

    /// Returns the active checkout mode reported by `SessionChanges`.
    #[must_use]
    pub fn checkout_mode(&self) -> Option<CheckoutMode> {
        self.checkout.as_ref().map(|c| c.mode)
    }

    /// Returns `(file_count, added_lines, removed_lines)` for non-index-only entries
    /// in the active working-tree `Summary` state, keeping index-only changes separate from net totals.
    #[must_use]
    pub fn net_change_totals(&self) -> Option<(usize, u32, u32)> {
        self.changes.totals()
    }

    /// Returns the count of `index_only` entries in the active working-tree `Summary` state.
    #[must_use]
    pub fn index_only_count(&self) -> usize {
        self.changes.index_only_count()
    }

    /// Toggles expansion for `path` in the checkout summary list.
    /// Returns `true` when the row is now expanded and detail should be fetched.
    pub fn toggle_change_expand(&mut self, path: &str) -> bool {
        self.changes.toggle_expand(path)
    }

    /// Applies a validated `ServerEvent::SessionChanges` reply.
    pub fn apply_session_changes(
        &mut self,
        checkout: SessionCheckoutIdentity,
        status: SessionChangesStatus,
    ) {
        if checkout.mode == CheckoutMode::Local {
            // Never represent a local checkout with a worktree ID.
            self.worktree_id = None;
            self.requested_worktree_id = None;
            self.review = None;
            self.reset_worktree_expanded();
        }
        self.checkout = Some(checkout);
        self.changes.apply_status(status);
    }

    /// Records the worktree the user is requesting a diff for so late responses
    /// for a previously viewed worktree are ignored.
    pub fn expect_worktree(&mut self, worktree_id: Option<String>) {
        if self.worktree_id != worktree_id {
            self.worktree_id = None;
            self.files.clear();
            self.accepted_hunks.clear();
            self.review = None;
            self.reset_worktree_expanded();
        }
        self.requested_worktree_id = worktree_id;
        self.outdated = false;
    }

    /// Makes the shown diff count as not loaded, but keeps the selection for the next one.
    pub fn mark_outdated(&mut self) {
        self.requested_worktree_id = None;
        self.outdated = true;
    }

    /// Whether a diff of `worktree_id` was requested or is shown.
    #[must_use]
    pub fn awaits(&self, worktree_id: &str) -> bool {
        !self.outdated
            && self
                .requested_worktree_id
                .as_deref()
                .or(self.worktree_id.as_deref())
                == Some(worktree_id)
    }

    /// Applies a `DiffUpdated` event.
    ///
    /// Ignores late responses for a worktree the user has already left. The first diff of a
    /// worktree has all hunks accepted. A refresh keeps the selection, and leaves hunks that
    /// are new or changed for the user to accept.
    pub fn apply_diff(&mut self, worktree_id: String, files: Vec<FileDiff>) {
        if let Some(ref expected) = self.requested_worktree_id
            && expected != &worktree_id
        {
            return;
        }
        self.requested_worktree_id = None;

        if self
            .review
            .as_ref()
            .is_some_and(|r| r.worktree_id != worktree_id)
        {
            self.review = None;
        }

        let is_refresh = self.worktree_id.as_deref() == Some(worktree_id.as_str());
        if !is_refresh {
            self.reset_worktree_expanded();
        } else {
            self.worktree_expanded
                .retain(|path| files.iter().any(|f| &f.path == path));
            if let Some((sel_path, ..)) = &self.worktree_selected {
                let prev = self.files.iter().find(|f| &f.path == sel_path);
                let next = files.iter().find(|f| &f.path == sel_path);
                if !self.worktree_expanded.contains(sel_path) || prev != next {
                    self.worktree_selected = None;
                }
            }
        }
        let merged = self.merged_hunks.get(&worktree_id);
        self.accepted_hunks = files
            .iter()
            .flat_map(|f| f.hunks.iter().map(|h| h.id.clone()))
            .filter(|id| !is_refresh || self.accepted_hunks.contains(id))
            .filter(|id| merged.is_none_or(|merged| !merged.contains(id)))
            .collect();
        self.worktree_id = Some(worktree_id);
        self.files = files;
        self.bump_worktree();
    }

    /// Returns `true` when the Review tab is showing the managed worktree diff list.
    #[must_use]
    pub fn shows_worktree_diff(&self) -> bool {
        !self.branch.active && self.worktree_id.is_some() && !self.files.is_empty()
    }

    /// Returns the active list mode currently shown by this Review tab.
    #[must_use]
    pub fn active_review_mode(&self) -> ReviewListMode {
        if self.branch.active {
            ReviewListMode::Branch
        } else if self.shows_worktree_diff() {
            ReviewListMode::Worktree
        } else {
            ReviewListMode::WorkingTree
        }
    }

    /// Whether this Review tab wraps long diff lines.
    #[must_use]
    pub fn wraps(&self, view: &FilesConfig) -> bool {
        match self.wrap_override {
            Some((wrap, preference)) if preference == view.word_wrap => wrap,
            _ => view.word_wrap,
        }
    }

    /// Flips line wrapping for this Review tab until the global preference changes.
    pub fn toggle_wrap(&mut self, view: &FilesConfig) {
        self.wrap_override = Some((!self.wraps(view), view.word_wrap));
    }

    /// Opens newly seen worktree files up to [`MAX_AUTO_EXPANDED_FILES`] when `open` is true.
    pub fn open_new_worktree_files(&mut self, open: bool) {
        let mut changed = false;
        for file in &self.files {
            if self.worktree_seen.insert(file.path.clone())
                && open
                && self.worktree_expanded.len() < MAX_AUTO_EXPANDED_FILES
            {
                self.worktree_expanded.insert(file.path.clone());
                changed = true;
            }
        }
        if changed {
            self.bump_worktree();
        }
    }

    /// Toggles expansion for `path` in the worktree file list.
    pub fn toggle_worktree_expand(&mut self, path: &str) -> bool {
        let now_open = if self.worktree_expanded.remove(path) {
            self.worktree_selected
                .take_if(|(selected, ..)| selected == path);
            false
        } else if self.files.iter().any(|f| f.path == path) {
            self.worktree_expanded.insert(path.to_string());
            true
        } else {
            return false;
        };
        self.bump_worktree();
        now_open
    }

    /// Returns `true` if `path` is currently expanded in the worktree file list.
    #[must_use]
    pub fn is_worktree_expanded(&self, path: &str) -> bool {
        self.worktree_expanded.contains(path)
    }

    /// Collapses every expanded worktree file and clears worktree line selection,
    /// remembering seen files so a refresh does not immediately re-open them.
    pub fn collapse_all_worktree(&mut self) {
        self.worktree_expanded.clear();
        self.worktree_selected = None;
        self.bump_worktree();
    }

    fn reset_worktree_expanded(&mut self) {
        self.worktree_expanded.clear();
        self.worktree_seen.clear();
        self.worktree_selected = None;
        self.bump_worktree();
    }

    /// Returns `true` if `row` is an interactive keyboard focus target in the virtualized list.
    #[must_use]
    pub fn is_row_focusable(&self, row: &ReviewRow) -> bool {
        match row {
            ReviewRow::ChangeFile { entry, .. } => has_inline_diff(entry),
            ReviewRow::WorktreeFile { .. } => true,
            ReviewRow::HunkHeader {
                interactive: true,
                hunk_id,
                ..
            } => !self.is_hunk_merged(hunk_id),
            _ => false,
        }
    }

    /// Moves keyboard focus to the next (`forward == true`) or previous (`forward == false`)
    /// focusable row in `rows`. Returns `None` and clears `focused_row` when stepping past
    /// the boundary so `Tab` / `Shift+Tab` can exit the list cleanly.
    pub fn step_review_focus(&mut self, rows: &[ReviewRow], forward: bool) -> Option<usize> {
        let next = match self.focused_row {
            None if forward => rows.iter().position(|r| self.is_row_focusable(r)),
            None => rows.iter().rposition(|r| self.is_row_focusable(r)),
            Some(cur) if forward => rows
                .iter()
                .enumerate()
                .skip(cur.saturating_add(1))
                .find(|(_, r)| self.is_row_focusable(r))
                .map(|(i, _)| i),
            Some(cur) => rows
                .iter()
                .enumerate()
                .take(cur.min(rows.len()))
                .rev()
                .find(|(_, r)| self.is_row_focusable(r))
                .map(|(i, _)| i),
        };
        self.focused_row = next;
        next
    }

    /// Moves keyboard focus with `Down` (`down == true`) or `Up` (`down == false`),
    /// clamping at the first or last focusable row instead of leaving the list.
    pub fn move_review_focus_arrow(&mut self, rows: &[ReviewRow], down: bool) -> Option<usize> {
        let target = match self.focused_row {
            None if down => rows.iter().position(|r| self.is_row_focusable(r)),
            None => rows.iter().rposition(|r| self.is_row_focusable(r)),
            Some(cur) if down => rows
                .iter()
                .enumerate()
                .skip(cur.saturating_add(1))
                .find(|(_, r)| self.is_row_focusable(r))
                .map(|(i, _)| i)
                .or_else(|| rows.iter().rposition(|r| self.is_row_focusable(r))),
            Some(cur) => rows
                .iter()
                .enumerate()
                .take(cur.min(rows.len()))
                .rev()
                .find(|(_, r)| self.is_row_focusable(r))
                .map(|(i, _)| i)
                .or_else(|| rows.iter().position(|r| self.is_row_focusable(r))),
        };
        self.focused_row = target;
        target
    }

    /// Jumps keyboard focus to the first (`first == true`) or last focusable row (`Home`/`End`).
    pub fn focus_review_edge(&mut self, rows: &[ReviewRow], first: bool) -> Option<usize> {
        let target = if first {
            rows.iter().position(|r| self.is_row_focusable(r))
        } else {
            rows.iter().rposition(|r| self.is_row_focusable(r))
        };
        self.focused_row = target;
        target
    }

    /// Clears `focused_row` if it no longer points to a focusable row in `rows`.
    pub fn clamp_review_focus(&mut self, rows: &[ReviewRow]) {
        if let Some(cur) = self.focused_row
            && rows.get(cur).is_none_or(|r| !self.is_row_focusable(r))
        {
            self.focused_row = None;
        }
    }

    /// Builds or returns the cached flat virtualized rows for the active Review mode.
    ///
    /// `total_cols` is the available character column width of the diff pane (used to wrap
    /// notices, failure reasons, and findings in all modes, and code lines when wrapping is on).
    /// When code wrapping is off, `widest_diff_cols` records the widest unwrapped diff line in
    /// display columns and `measure_row` identifies a cheap row for `uniform_list` sizing.
    pub fn review_rows(&mut self, total_cols: usize, view: &FilesConfig) -> Arc<ReviewRows> {
        let mode = self.active_review_mode();
        let wrap_code = self.wraps(view);
        let pane_cols = total_cols.max(20);
        let data_rev = match mode {
            ReviewListMode::WorkingTree => self.changes.revision(),
            ReviewListMode::Branch => self.branch.list.revision(),
            ReviewListMode::Worktree => self.worktree_revision,
        };
        let key = ReviewRowsKey {
            mode,
            data_rev,
            pane_cols,
            wrap_code,
            tab_width: view.tab_width,
            line_numbers: view.line_numbers,
        };
        if let Some((cached_key, cached)) = &self.review_rows_cache
            && *cached_key == key
        {
            return Arc::clone(cached);
        }

        let built = Arc::new(self.build_review_rows(mode, pane_cols, wrap_code, view));
        self.review_rows_cache = Some((key, Arc::clone(&built)));
        built
    }

    fn build_review_rows(
        &self,
        mode: ReviewListMode,
        pane_cols: usize,
        wrap_code: bool,
        view: &FilesConfig,
    ) -> ReviewRows {
        let note_cols = pane_cols.saturating_sub(2).max(20);
        let mut rows = Vec::new();
        let mut widest_diff_cols: Option<usize> = None;
        let mut measure_row: Option<usize> = None;

        let push_notice = |rows: &mut Vec<ReviewRow>, full_text: String, tone: ReviewNoteTone| {
            for (part, text) in wrap_columns(&full_text, note_cols).into_iter().enumerate() {
                rows.push(ReviewRow::Notice {
                    full_text: full_text.clone(),
                    text,
                    part,
                    tone,
                });
            }
        };

        let push_file_note = |rows: &mut Vec<ReviewRow>,
                              file_path: &str,
                              full_text: String,
                              tone: ReviewNoteTone| {
            for (part, text) in wrap_columns(&full_text, note_cols).into_iter().enumerate() {
                rows.push(ReviewRow::FileNote {
                    file_path: file_path.to_string(),
                    full_text: full_text.clone(),
                    text,
                    part,
                    tone,
                });
            }
        };

        let push_finding = |rows: &mut Vec<ReviewRow>,
                            file_path: Option<String>,
                            finding: &ReviewFinding,
                            place: &str,
                            in_code_block: bool| {
            let full_text = format_review_finding_text(finding, place);
            let parts = wrap_columns(&full_text, note_cols);
            let last_part = parts.len().saturating_sub(1);
            for (part, text) in parts.into_iter().enumerate() {
                let edge = if in_code_block {
                    DiffBlockEdge::default()
                } else {
                    DiffBlockEdge {
                        first: part == 0,
                        last: part == last_part,
                    }
                };
                rows.push(ReviewRow::Finding {
                    file_path: file_path.clone(),
                    finding: finding.clone(),
                    full_text: full_text.clone(),
                    text,
                    part,
                    in_code_block,
                    edge,
                });
            }
        };

        let push_diff_block = |rows: &mut Vec<ReviewRow>,
                               widest_diff_cols: &mut Option<usize>,
                               measure_row: &mut Option<usize>,
                               file_idx: usize,
                               file: &FileDiff,
                               worktree_mode: bool| {
            let gutter_digits = file_gutter_digits(file);
            let gutter_cols = if view.line_numbers {
                2 * (gutter_digits + 1)
            } else {
                0
            };
            let sign_cols = 2usize;
            let file_code_cols = if wrap_code {
                pane_cols.saturating_sub(gutter_cols + sign_cols).max(20)
            } else {
                usize::MAX
            };
            let block_start = rows.len();
            let mut row_idx = 0usize;

            for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                let hunk_row_idx = rows.len();
                let header_text = format!(
                    "@@ -{},{} +{},{} @@",
                    hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
                );
                rows.push(ReviewRow::HunkHeader {
                    file_idx,
                    file_path: file.path.clone(),
                    hunk_idx,
                    hunk_id: hunk.id.clone(),
                    text: header_text,
                    interactive: worktree_mode,
                    edge: DiffBlockEdge::default(),
                });

                let hunk_findings = if worktree_mode {
                    self.findings_for_hunk(&file.path, hunk)
                } else {
                    Vec::new()
                };

                for (old_line, new_line, line) in numbered_lines(hunk) {
                    let expanded = if worktree_mode {
                        whole_diff_text(&line.content, view.tab_width)
                    } else {
                        review_diff_text(&line.content, view.tab_width)
                    };
                    if wrap_code {
                        for (part, text) in wrap_columns(&expanded, file_code_cols)
                            .into_iter()
                            .enumerate()
                        {
                            rows.push(ReviewRow::DiffLine {
                                file_idx,
                                file_path: file.path.clone(),
                                line_row: row_idx,
                                part,
                                old_line,
                                new_line,
                                kind: line.kind,
                                text: SharedString::from(text),
                                gutter_digits,
                                edge: DiffBlockEdge::default(),
                            });
                        }
                    } else {
                        let width_cols = gutter_cols + sign_cols + display_cols(&expanded);
                        if widest_diff_cols.is_none_or(|best| width_cols > best) {
                            *widest_diff_cols = Some(width_cols);
                        }
                        if measure_row.is_none() {
                            *measure_row = Some(hunk_row_idx);
                        }
                        rows.push(ReviewRow::DiffLine {
                            file_idx,
                            file_path: file.path.clone(),
                            line_row: row_idx,
                            part: 0,
                            old_line,
                            new_line,
                            kind: line.kind,
                            text: SharedString::from(expanded),
                            gutter_digits,
                            edge: DiffBlockEdge::default(),
                        });
                    }
                    if let Some(new_line_no) = new_line {
                        let place = format!("L{new_line_no}: ");
                        for finding in hunk_findings
                            .iter()
                            .filter(|f| f.line.map(|n| n as usize) == Some(new_line_no))
                        {
                            push_finding(rows, Some(file.path.clone()), finding, &place, true);
                        }
                    }
                    row_idx += 1;
                }
            }

            if rows.len() > block_start {
                rows[block_start].set_edge_first();
                if let Some(last) = rows.last_mut() {
                    last.set_edge_last();
                }
            }
        };

        match mode {
            ReviewListMode::Worktree => {
                for finding in self.findings_for_unknown_files() {
                    let place = format!("{}: ", finding.file);
                    push_finding(&mut rows, None, finding, &place, false);
                }
                for (file_idx, file) in self.files.iter().enumerate() {
                    let expanded = self.is_worktree_expanded(&file.path);
                    let (added, removed) = file_diff_line_counts(file);
                    let findings_count = self.findings_for_file(&file.path).len()
                        + file
                            .hunks
                            .iter()
                            .map(|h| self.findings_for_hunk(&file.path, h).len())
                            .sum::<usize>();
                    rows.push(ReviewRow::WorktreeFile {
                        file_idx,
                        path: file.path.clone(),
                        status: file.status,
                        added,
                        removed,
                        total_hunks: file.hunks.len(),
                        findings_count,
                        expanded,
                    });
                    if expanded {
                        for finding in self.findings_for_file(&file.path) {
                            push_finding(&mut rows, Some(file.path.clone()), finding, "", false);
                        }
                        if file.hunks.is_empty() {
                            push_file_note(
                                &mut rows,
                                &file.path,
                                "No line changes.".to_string(),
                                ReviewNoteTone::Muted,
                            );
                        } else {
                            push_diff_block(
                                &mut rows,
                                &mut widest_diff_cols,
                                &mut measure_row,
                                file_idx,
                                file,
                                true,
                            );
                        }
                    }
                }
            }
            ReviewListMode::WorkingTree | ReviewListMode::Branch => {
                let branch_mode = mode == ReviewListMode::Branch;
                let list = if branch_mode {
                    &self.branch.list
                } else {
                    &self.changes
                };
                if let Some(ChangesViewState::Summary { files, partial }) = &list.state {
                    if *partial {
                        push_notice(
                            &mut rows,
                            "Partial results: showing changes within the review budget."
                                .to_string(),
                            ReviewNoteTone::Warning,
                        );
                    }
                    for (file_idx, file) in files.iter().enumerate() {
                        let expanded = list.is_expanded(&file.path);
                        rows.push(ReviewRow::ChangeFile {
                            file_idx,
                            entry: file.clone(),
                            expanded,
                        });
                        if !expanded {
                            continue;
                        }
                        let mut about: Vec<String> = Vec::new();
                        if let Some(old) = &file.old_path {
                            about.push(format!("Renamed from {}", sanitize_single_line(old)));
                        }
                        if !branch_mode {
                            about.push(change_attribution_note(file.attribution).to_string());
                            if file.untracked {
                                about.push("Untracked".to_string());
                            }
                        }
                        if !about.is_empty() {
                            push_file_note(
                                &mut rows,
                                &file.path,
                                about.join(" · "),
                                ReviewNoteTone::Muted,
                            );
                        }
                        match list.expanded.get(&file.path) {
                            Some(FileDetail::Ready(detail)) if detail.file.hunks.is_empty() => {
                                push_file_note(
                                    &mut rows,
                                    &file.path,
                                    "No line changes.".to_string(),
                                    ReviewNoteTone::Muted,
                                );
                            }
                            Some(FileDetail::Ready(detail)) => {
                                push_diff_block(
                                    &mut rows,
                                    &mut widest_diff_cols,
                                    &mut measure_row,
                                    file_idx,
                                    &detail.file,
                                    false,
                                );
                            }
                            Some(FileDetail::Failed(reason)) => {
                                push_file_note(
                                    &mut rows,
                                    &file.path,
                                    sanitize_single_line(reason),
                                    ReviewNoteTone::Warning,
                                );
                            }
                            _ => {
                                push_file_note(
                                    &mut rows,
                                    &file.path,
                                    "Loading diff…".to_string(),
                                    ReviewNoteTone::Muted,
                                );
                            }
                        }
                    }
                }
            }
        }

        ReviewRows {
            rows,
            widest_diff_cols,
            measure_row,
        }
    }

    /// Selects a diff line of `path` in worktree mode, or extends the selection to it.
    pub fn select_worktree_line(&mut self, path: &str, row: usize, extend: bool) {
        let anchor = self
            .worktree_selected
            .as_ref()
            .filter(|(selected, ..)| extend && selected == path)
            .map_or(row, |(_, anchor, _)| *anchor);
        self.worktree_selected = Some((path.to_string(), anchor, row));
    }

    /// Clears the active worktree diff line selection.
    pub fn clear_worktree_selection(&mut self) {
        self.worktree_selected = None;
    }

    /// Returns the normalized `(start_row, end_row)` selection in worktree mode if it matches `path`.
    #[must_use]
    pub fn worktree_selected_range_for(&self, path: &str) -> Option<(usize, usize)> {
        self.worktree_selected
            .as_ref()
            .filter(|(selected, ..)| selected == path)
            .map(|(_, a, b)| (*a.min(b), *a.max(b)))
    }

    /// Returns `true` if `row` of `path` is selected in worktree mode.
    #[must_use]
    pub fn is_worktree_line_selected(&self, path: &str, row: usize) -> bool {
        self.worktree_selected_range_for(path)
            .is_some_and(|(lo, hi)| row >= lo && row <= hi)
    }

    /// Returns `(file_count, added_lines, removed_lines)` for the active worktree diff.
    #[must_use]
    pub fn worktree_totals(&self) -> Option<(usize, u32, u32)> {
        if self.files.is_empty() {
            return None;
        }
        let mut added = 0u32;
        let mut removed = 0u32;
        for file in &self.files {
            let (a, r) = file_diff_line_counts(file);
            added = added.saturating_add(a);
            removed = removed.saturating_add(r);
        }
        Some((self.files.len(), added, removed))
    }

    /// Returns `(file_path, start_row, end_row)` for the active diff line selection, if any.
    #[must_use]
    pub fn selected_diff_selection(&self) -> Option<(&str, usize, usize)> {
        if self.branch.active {
            self.branch.list.selected_info()
        } else if self.shows_worktree_diff() {
            self.worktree_selected
                .as_ref()
                .map(|(path, a, b)| (path.as_str(), *a.min(b), *a.max(b)))
        } else {
            self.changes.selected_info()
        }
    }

    /// Returns the plain text of the currently selected diff lines in the active Review view.
    #[must_use]
    pub fn selected_diff_text(&self) -> Option<String> {
        if self.branch.active {
            self.branch.list.selected_text()
        } else if self.shows_worktree_diff() {
            let (path, a, b) = self.worktree_selected.as_ref()?;
            let file = self.files.iter().find(|f| &f.path == path)?;
            selected_diff_lines_text(file, *a, *b)
        } else {
            self.changes.selected_text()
        }
    }

    /// Formats the selected diff lines in the active Review view as a Zeal `@` mention.
    #[must_use]
    pub fn selected_diff_mention(&self) -> Option<String> {
        if self.branch.active {
            self.branch.list.selected_mention()
        } else if self.shows_worktree_diff() {
            let (path, a, b) = self.worktree_selected.as_ref()?;
            let file = self.files.iter().find(|f| &f.path == path)?;
            selected_diff_lines_mention(file, *a, *b)
        } else {
            self.changes.selected_mention()
        }
    }

    /// Whether an `@` mention of a shown line in main chat, and in side chat, reads the shown
    /// checkout. Side questions read the main checkout, and neither reads another branch.
    #[must_use]
    pub fn mention_targets(&self) -> (bool, bool) {
        let main = !self.branch.active || self.branch.branch.is_none();
        let in_worktree = self.worktree_id.is_some()
            || self
                .checkout
                .as_ref()
                .is_some_and(|checkout| checkout.mode == CheckoutMode::Worktree);
        (main, main && !in_worktree)
    }

    /// Clears the diff line selection in the active Review view.
    pub fn clear_diff_selection(&mut self) {
        if self.branch.active {
            self.branch.list.clear_selection();
        } else if self.shows_worktree_diff() {
            self.clear_worktree_selection();
        } else {
            self.changes.clear_selection();
        }
    }

    /// Stores a cross-agent review result when it matches the active or
    /// expected worktree.
    pub fn apply_review(&mut self, review: CrossReviewSummary) {
        let matches_active = self.worktree_id.as_deref() == Some(review.worktree_id.as_str());
        let matches_expected = self.worktree_id.is_none()
            && self.requested_worktree_id.as_deref() == Some(review.worktree_id.as_str());
        if matches_active || matches_expected {
            self.review = Some(review);
            self.bump_worktree();
        }
    }

    /// Records a completed merge of `hunk_ids`, which cannot be selected again.
    pub fn record_merged(
        &mut self,
        worktree_id: &str,
        hunk_ids: Vec<String>,
        applied_files: &[String],
        applied_hunks: usize,
    ) {
        for id in &hunk_ids {
            self.accepted_hunks.remove(id);
        }
        self.merged_hunks
            .entry(worktree_id.to_string())
            .or_default()
            .extend(hunk_ids);
        if self.worktree_id.as_deref() == Some(worktree_id) {
            self.last_merge_report = Some(format!(
                "Merged {applied_hunks} hunk(s) across {} file(s)",
                applied_files.len()
            ));
        }
    }

    /// Returns `true` if `hunk_id` of the shown worktree was merged before.
    #[must_use]
    pub fn is_hunk_merged(&self, hunk_id: &str) -> bool {
        self.worktree_id
            .as_ref()
            .and_then(|id| self.merged_hunks.get(id))
            .is_some_and(|merged| merged.contains(hunk_id))
    }

    /// Toggles accept/reject for `hunk_id` if it belongs to the current diff.
    pub fn toggle_hunk(&mut self, hunk_id: &str) {
        if !self.has_hunk(hunk_id) || self.is_hunk_merged(hunk_id) {
            return;
        }
        if !self.accepted_hunks.remove(hunk_id) {
            self.accepted_hunks.insert(hunk_id.to_string());
        }
    }

    /// Explicitly sets whether `hunk_id` is accepted.
    pub fn set_hunk_accepted(&mut self, hunk_id: &str, accepted: bool) {
        if !self.has_hunk(hunk_id) || self.is_hunk_merged(hunk_id) {
            return;
        }
        if accepted {
            self.accepted_hunks.insert(hunk_id.to_string());
        } else {
            self.accepted_hunks.remove(hunk_id);
        }
    }

    /// Returns `true` if `hunk_id` is currently marked accepted.
    #[must_use]
    pub fn is_hunk_accepted(&self, hunk_id: &str) -> bool {
        self.accepted_hunks.contains(hunk_id)
    }

    fn has_hunk(&self, hunk_id: &str) -> bool {
        self.files
            .iter()
            .any(|f| f.hunks.iter().any(|h| h.id == hunk_id))
    }

    /// Returns cross-review findings attached to `hunk` by its NEW line numbers.
    #[must_use]
    pub fn findings_for_hunk(&self, file_path: &str, hunk: &DiffHunk) -> Vec<&ReviewFinding> {
        let Some(ref review) = self.review else {
            return Vec::new();
        };
        let new_lines = hunk_new_line_numbers(hunk);
        review
            .findings
            .iter()
            .filter(|f| {
                f.file == file_path
                    && f.line
                        .is_some_and(|line| new_lines.contains(&(line as usize)))
            })
            .collect()
    }

    /// Returns file-level findings for `file_path` (either `line: None` or a
    /// line number that does not fall inside any hunk of `file_path`).
    #[must_use]
    pub fn findings_for_file(&self, file_path: &str) -> Vec<&ReviewFinding> {
        let Some(ref review) = self.review else {
            return Vec::new();
        };
        let Some(file) = self.files.iter().find(|f| f.path == file_path) else {
            return Vec::new();
        };
        let all_hunk_new_lines: HashSet<usize> =
            file.hunks.iter().flat_map(hunk_new_line_numbers).collect();
        review
            .findings
            .iter()
            .filter(|f| {
                f.file == file_path
                    && match f.line {
                        None => true,
                        Some(line) => !all_hunk_new_lines.contains(&(line as usize)),
                    }
            })
            .collect()
    }

    /// Returns findings targeting files not present in `self.files` (shown at
    /// the top of the diff view so no review finding is ever lost).
    #[must_use]
    pub fn findings_for_unknown_files(&self) -> Vec<&ReviewFinding> {
        let Some(ref review) = self.review else {
            return Vec::new();
        };
        review
            .findings
            .iter()
            .filter(|f| !self.files.iter().any(|file| file.path == f.file))
            .collect()
    }

    /// Builds an `ApplyWorktreeHunks` command for accepted hunks, returning
    /// `None` if no worktree is active, Branch review mode is active, or no hunks are accepted.
    #[must_use]
    pub fn build_apply_command(&self) -> Option<ClientCommand> {
        if self.branch.active {
            return None;
        }
        let worktree_id = self.worktree_id.clone()?;
        let selected_hunk_ids: Vec<String> = self
            .files
            .iter()
            .flat_map(|f| f.hunks.iter())
            .filter(|h| self.accepted_hunks.contains(&h.id))
            .map(|h| h.id.clone())
            .collect();
        if selected_hunk_ids.is_empty() {
            return None;
        }
        Some(ClientCommand::ApplyWorktreeHunks {
            worktree_id,
            selected_hunk_ids,
        })
    }

    /// Builds a `RemoveWorktree` command discarding the reviewed worktree.
    #[must_use]
    pub fn build_remove_command(&self) -> Option<ClientCommand> {
        Some(ClientCommand::RemoveWorktree {
            worktree_id: self.worktree_id.clone()?,
            force: true,
        })
    }

    /// Builds a `RequestCrossReview` command for the active worktree.
    #[must_use]
    pub fn build_request_review_command(&self, session_id: &str) -> Option<ClientCommand> {
        Some(ClientCommand::RequestCrossReview {
            session_id: session_id.to_string(),
            worktree_id: self.worktree_id.clone()?,
            reviewer_backend: None,
            reviewer_model: None,
        })
    }

    /// Builds an `AddressReviewFindings` command for the active review.
    #[must_use]
    pub fn build_address_findings_command(&self, session_id: &str) -> Option<ClientCommand> {
        let review = self.review.as_ref()?;
        Some(ClientCommand::AddressReviewFindings {
            session_id: session_id.to_string(),
            review_id: review.id.clone(),
        })
    }
}

fn hunk_new_line_numbers(hunk: &DiffHunk) -> HashSet<usize> {
    let mut lines = HashSet::new();
    let mut new_line = hunk.new_start;
    for line in &hunk.lines {
        if line.kind != DiffLineKind::Remove {
            lines.insert(new_line);
            new_line += 1;
        }
    }
    lines
}

/// One row of the open file, which fits into the width it was made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    pub line: usize,
    /// Whether the row continues the line of the row above.
    pub continued: bool,
    pub text: String,
}

/// One visible node in the expandable left-side file explorer tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTreeRow {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
    pub loading: bool,
}

/// Minimum logical width of the Files tree column when shown beside code.
pub const FILES_MIN_TREE_PX: f32 = 160.0;

/// Logical width of the divider between tree and code viewer inside Files.
pub const FILES_DIVIDER_PX: f32 = 8.0;

/// Minimum logical width of the Files code viewer column when shown beside the tree.
pub const FILES_MIN_VIEWER_PX: f32 = 320.0;

/// Minimum individual Files cell width required to show tree and code together.
pub const FILES_SPLIT_MIN_WIDTH_PX: f32 =
    FILES_MIN_TREE_PX + FILES_DIVIDER_PX + FILES_MIN_VIEWER_PX;

/// Returns `true` when tree and code fit side by side inside `cell_width`.
#[must_use]
pub fn files_shows_tree_and_code(cell_width: f32, explorer_open: bool) -> bool {
    explorer_open && cell_width >= FILES_SPLIT_MIN_WIDTH_PX
}

/// Pure state for the Files explorer + code viewer tab with line-range `@` mention formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileViewerState {
    pub current_dir: Option<String>,
    pub requested_dir: Option<Option<String>>,
    pub entries: Vec<WorkspaceFileEntry>,
    /// Cached directory listings keyed by relative directory path (`None` = workspace root).
    pub dir_cache: HashMap<Option<String>, Vec<WorkspaceFileEntry>>,
    /// Relative directory paths currently expanded in the explorer tree.
    pub expanded_dirs: HashSet<String>,
    /// Directories with an in-flight `ListWorkspaceFiles` request.
    pub pending_dirs: HashSet<Option<String>>,
    /// Whether the left-side file explorer column is visible when wide enough.
    pub explorer_open: bool,
    /// In compact mode (`< 488 px`), whether code view is shown instead of the tree.
    pub compact_show_code: bool,
    /// The tab's own wrap choice, with the preference it was made against.
    wrap_override: Option<(bool, bool)>,
    /// Preserved tree scroll offset across compact tree/code toggles.
    pub tree_scroll_offset: u32,
    pub open_path: Option<String>,
    pub(crate) reveal_line: Option<usize>,
    pub requested_file: Option<String>,
    pub start_line: usize,
    pub total_lines: usize,
    pub truncated: bool,
    pub content: String,
    pub selected_lines: Option<(usize, usize)>,
    /// Monotonic generation bumped on `reset()` to discard stale async replies.
    pub generation: u64,
    rows: CachedRows<(usize, u8), FileRow>,
}

impl Default for FileViewerState {
    fn default() -> Self {
        Self {
            current_dir: None,
            requested_dir: None,
            entries: Vec::new(),
            dir_cache: HashMap::new(),
            expanded_dirs: HashSet::new(),
            pending_dirs: HashSet::new(),
            explorer_open: true,
            compact_show_code: false,
            wrap_override: None,
            tree_scroll_offset: 0,
            open_path: None,
            reveal_line: None,
            requested_file: None,
            start_line: 0,
            total_lines: 0,
            truncated: false,
            content: String::new(),
            selected_lines: None,
            generation: 0,
            rows: None,
        }
    }
}

impl FileViewerState {
    /// Clears all directory, open file, and selection state.
    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.current_dir = None;
        self.requested_dir = None;
        self.entries.clear();
        self.dir_cache.clear();
        self.expanded_dirs.clear();
        self.pending_dirs.clear();
        self.open_path = None;
        self.reveal_line = None;
        self.requested_file = None;
        self.start_line = 0;
        self.total_lines = 0;
        self.truncated = false;
        self.content.clear();
        self.selected_lines = None;
        self.rows = None;
    }

    /// Builds the command that reads one page of `path`, starting at `start_line`.
    pub fn read_page(
        &mut self,
        session_id: &str,
        path: String,
        start_line: usize,
    ) -> ClientCommand {
        self.expect_file(path.clone());
        let start_line = start_line.max(1);
        ClientCommand::ReadWorkspaceFile {
            session_id: session_id.to_string(),
            path,
            start_line: Some(start_line),
            end_line: Some(start_line + FILE_PAGE_LINES - 1),
            request_id: None,
        }
    }

    /// First and last shown line, or `None` for an empty file.
    #[must_use]
    pub fn shown_lines(&self) -> Option<(usize, usize)> {
        let count = self.content.lines().count();
        let start = self.start_line.max(1);
        (count > 0).then(|| (start, start + count - 1))
    }

    /// First line of the page before the shown one.
    #[must_use]
    pub fn previous_page(&self) -> Option<usize> {
        (self.start_line > 1).then(|| self.start_line.saturating_sub(FILE_PAGE_LINES).max(1))
    }

    /// First line of the page after the shown one.
    #[must_use]
    pub fn next_page(&self) -> Option<usize> {
        let (_, end) = self.shown_lines()?;
        (end < self.total_lines).then_some(end + 1)
    }

    /// Whether the directory has more entries than are listed.
    #[must_use]
    pub fn may_miss_entries(&self) -> bool {
        self.entries.len() >= MAX_LISTED_ENTRIES
    }

    /// Rows for the viewer, keeping source line numbers: wrapped at `cols`, or one
    /// per source line for horizontal scrolling.
    pub fn display_rows(&mut self, cols: usize, view: &FilesConfig) -> Arc<Vec<FileRow>> {
        let cols = if self.wraps(view) { cols } else { usize::MAX };
        self.rows(cols, view.tab_width)
    }

    /// Whether this tab wraps long lines.
    #[must_use]
    pub fn wraps(&self, view: &FilesConfig) -> bool {
        match self.wrap_override {
            Some((wrap, preference)) if preference == view.word_wrap => wrap,
            _ => view.word_wrap,
        }
    }

    /// Flips wrapping for this tab, until the preference changes.
    pub fn toggle_wrap(&mut self, view: &FilesConfig) {
        self.wrap_override = Some((!self.wraps(view), view.word_wrap));
    }

    /// The shown lines, in rows of at most `cols` columns.
    pub fn rows(&mut self, cols: usize, tab_width: u8) -> Arc<Vec<FileRow>> {
        if let Some((shown, rows)) = &self.rows
            && *shown == (cols, tab_width)
        {
            return Arc::clone(rows);
        }
        let start = self.start_line.max(1);
        let mut rows = Vec::new();
        for (idx, line) in self.content.lines().enumerate() {
            let parts = wrap_columns(&reveal_with_tabs(line, tab_width), cols);
            rows.extend(parts.into_iter().enumerate().map(|(part, text)| FileRow {
                line: start + idx,
                continued: part > 0,
                text,
            }));
        }
        let rows = Arc::new(rows);
        self.rows = Some(((cols, tab_width), Arc::clone(&rows)));
        rows
    }

    /// Records the directory currently requested so late responses for earlier
    /// directories are ignored.
    pub fn expect_dir(&mut self, path: Option<String>) {
        self.requested_dir = Some(path.clone());
        self.pending_dirs.insert(path);
    }

    /// Marks a subdirectory in the tree as having an in-flight listing request
    /// without changing `current_dir`.
    pub fn expect_tree_dir(&mut self, path: Option<String>) {
        self.pending_dirs.insert(path);
    }

    /// Toggles expansion of `dir_path` in the explorer tree.
    /// Returns `true` if the directory needs to be fetched from the daemon.
    pub fn toggle_dir(&mut self, dir_path: &str) -> bool {
        if self.expanded_dirs.remove(dir_path) {
            false
        } else {
            self.expanded_dirs.insert(dir_path.to_string());
            let key = Some(dir_path.to_string());
            if self.dir_cache.contains_key(&key) {
                false
            } else {
                self.pending_dirs.insert(key);
                true
            }
        }
    }

    /// Collapses all expanded folders in the explorer tree.
    pub fn collapse_all_dirs(&mut self) {
        self.expanded_dirs.clear();
    }

    /// Clears cached directory listings and returns the list of directories
    /// (current root + expanded subdirectories) to re-fetch.
    pub fn prepare_refresh(&mut self) -> Vec<Option<String>> {
        self.dir_cache.clear();
        let mut dirs = vec![self.current_dir.clone()];
        self.pending_dirs.insert(self.current_dir.clone());
        self.requested_dir = Some(self.current_dir.clone());
        let mut expanded: Vec<String> = self.expanded_dirs.iter().cloned().collect();
        expanded.sort();
        for dir in expanded {
            let key = Some(dir);
            self.pending_dirs.insert(key.clone());
            dirs.push(key);
        }
        dirs
    }

    /// Builds the flattened visible tree rows starting from `current_dir`,
    /// sorting directories before files alphabetically.
    #[must_use]
    pub fn flattened_tree(&self) -> Vec<FileTreeRow> {
        let mut out = Vec::new();
        self.push_tree_level(&self.current_dir, 0, &mut out);
        out
    }

    fn push_tree_level(&self, dir: &Option<String>, depth: usize, out: &mut Vec<FileTreeRow>) {
        let entries: &[WorkspaceFileEntry] = self
            .dir_cache
            .get(dir)
            .map(Vec::as_slice)
            .unwrap_or_else(|| {
                if dir == &self.current_dir {
                    self.entries.as_slice()
                } else {
                    &[]
                }
            });
        for entry in entries {
            let name = entry
                .path
                .rsplit(['/', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(&entry.path)
                .to_string();
            let expanded = entry.is_dir && self.expanded_dirs.contains(&entry.path);
            let loading = expanded && self.pending_dirs.contains(&Some(entry.path.clone()));
            out.push(FileTreeRow {
                path: entry.path.clone(),
                name,
                is_dir: entry.is_dir,
                depth,
                expanded,
                loading,
            });
            if expanded && depth < 12 {
                self.push_tree_level(&Some(entry.path.clone()), depth + 1, out);
            }
        }
    }

    /// Records the file currently requested so late responses for earlier files
    /// are ignored.
    pub fn expect_file(&mut self, path: String) {
        self.requested_file = Some(path);
        self.selected_lines = None;
    }

    /// Applies a `WorkspaceFileList` response unless it is stale.
    pub fn apply_file_list(&mut self, path: Option<String>, mut entries: Vec<WorkspaceFileEntry>) {
        let is_pending_tree = self.pending_dirs.remove(&path);
        let matches_requested = self.requested_dir.as_ref() == Some(&path);
        if !is_pending_tree && self.requested_dir.is_some() && !matches_requested {
            return;
        }
        entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                a.path
                    .to_ascii_lowercase()
                    .cmp(&b.path.to_ascii_lowercase())
            })
        });
        self.dir_cache.insert(path.clone(), entries.clone());
        if matches_requested || (self.requested_dir.is_none() && path == self.current_dir) {
            self.current_dir = path;
            self.entries = entries;
            self.requested_dir = None;
        }
    }

    /// Applies a `WorkspaceFileContent` response unless it is stale.
    pub fn apply_file_content(
        &mut self,
        path: String,
        start_line: usize,
        total_lines: usize,
        truncated: bool,
        content: String,
    ) {
        if let Some(ref expected) = self.requested_file
            && expected != &path
        {
            return;
        }
        self.open_path = Some(path);
        self.start_line = start_line;
        self.total_lines = total_lines;
        self.truncated = truncated;
        self.content = content;
        self.rows = None;
        self.selected_lines = None;
        self.reveal_line = None;
        self.requested_file = None;
    }

    /// Sets the 1-based inclusive line selection range (normalized so `start <= end`).
    pub fn select_lines(&mut self, start: usize, end: usize) {
        if start == 0 || end == 0 {
            self.selected_lines = None;
        } else {
            self.selected_lines = Some((start.min(end), start.max(end)));
        }
    }

    /// Clears the active line selection.
    pub fn clear_selection(&mut self) {
        self.selected_lines = None;
    }

    /// Formats the selected line range as a Zeal `@` mention readable by
    /// `zeal-core`'s mention resolver (`@path:12-25`, `@path:12`, or
    /// `@"path with spaces":12-25`).
    #[must_use]
    pub fn format_line_range_mention(&self) -> Option<String> {
        let path = self.open_path.as_deref()?;
        let (start, end) = self.selected_lines?;
        format_path_line_range_mention(path, start, end)
    }
}

/// Pure state for the Checkpoints rewind timeline tab.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CheckpointsPanelState {
    pub checkpoints: Vec<CheckpointSummary>,
    pub last_restore_report: Option<String>,
    pub highlighted_checkpoint_id: Option<String>,
}

impl CheckpointsPanelState {
    /// Clears checkpoints and restore report (used on session switch).
    pub fn reset(&mut self) {
        self.checkpoints.clear();
        self.last_restore_report = None;
        self.highlighted_checkpoint_id = None;
    }

    /// Replaces the displayed checkpoint timeline.
    pub fn set_checkpoints(&mut self, checkpoints: Vec<CheckpointSummary>) {
        self.checkpoints = checkpoints;
    }

    /// Prepends a newly created checkpoint (deduplicating by `checkpoint_id`).
    pub fn push_created(&mut self, checkpoint: CheckpointSummary) {
        self.checkpoints
            .retain(|c| c.checkpoint_id != checkpoint.checkpoint_id);
        self.checkpoints.insert(0, checkpoint);
    }

    /// Records the summary of the most recent `CheckpointRestored` event.
    pub fn record_restored(
        &mut self,
        checkpoint_id: &str,
        restored_files: u32,
        deleted_files: u32,
        skipped: &[String],
    ) {
        let mut msg = format!(
            "Rewound to {checkpoint_id} ({restored_files} restored, {deleted_files} deleted)"
        );
        if !skipped.is_empty() {
            msg.push_str(&format!(", {} skipped", skipped.len()));
        }
        self.last_restore_report = Some(msg);
    }

    /// Builds a `RestoreCheckpoint` command.
    #[must_use]
    pub fn build_restore_command(&self, session_id: &str, checkpoint_id: &str) -> ClientCommand {
        ClientCommand::RestoreCheckpoint {
            session_id: session_id.to_string(),
            checkpoint_id: checkpoint_id.to_string(),
        }
    }
}

/// Default number of background tasks or delegated subagents shown in the sidebar
/// before the user reveals additional entries.
pub const DEFAULT_SIDEBAR_TASK_ROWS: usize = 50;

/// Summary counts for the sidebar Tasks & Subagents header.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SidebarWorkCounts {
    pub attention: usize,
    pub running: usize,
    pub tasks: usize,
    pub subagents: usize,
}

/// Pure state for the collapsible Left Pane (workspaces, tasks, subagents, provider health).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LeftPaneState {
    pub tasks: Vec<TaskSummary>,
    pub subagents: Vec<SubagentSummary>,
    pub providers: Vec<ProviderHealthEntry>,
    /// Whether the collapsible Tasks & Subagents section in the left pane is collapsed.
    pub tasks_section_collapsed: bool,
    /// Number of task rows currently revealed (`0` means [`DEFAULT_SIDEBAR_TASK_ROWS`]).
    pub tasks_display_limit: usize,
    /// Number of subagent rows currently revealed (`0` means [`DEFAULT_SIDEBAR_TASK_ROWS`]).
    pub subagents_display_limit: usize,
    /// Shows only threads whose title or workspace contains this text.
    pub thread_filter: String,
    /// Session whose 3-dots overflow menu is currently open.
    pub thread_menu_session_id: Option<String>,
    /// Window-space `(x, y)` position where the 3-dots trigger was clicked.
    pub thread_menu_anchor: Option<(i32, i32)>,
    /// Whether the inline "Add to project" picker inside the thread menu is expanded.
    pub thread_menu_assign_open: bool,
    /// Session currently being renamed inline in the left pane.
    pub renaming_session_id: Option<String>,
    /// Editable draft title while `renaming_session_id` is active.
    pub rename_draft: String,
    /// Whether the collapsible `Archived` section in the left pane is expanded.
    pub show_archived: bool,
    /// Project (`workspace_root`) whose 3-dots overflow menu is currently open.
    pub project_menu_workspace: Option<String>,
    /// Window-space `(x, y)` position where the project 3-dots trigger was clicked.
    pub project_menu_anchor: Option<(i32, i32)>,
    /// Normalized workspace keys pinned to the top of the project list.
    pub pinned_projects: HashSet<String>,
    /// Custom user-renamed display names keyed by normalized workspace key.
    pub project_display_names: HashMap<String, String>,
    /// Project (`workspace_root`) currently being renamed inline in the left pane.
    pub renaming_project_workspace: Option<String>,
    /// Editable draft display name while `renaming_project_workspace` is active.
    pub project_rename_draft: String,
    /// Normalized workspace keys whose chat lists are currently collapsed.
    pub collapsed_projects: HashSet<String>,
    /// Custom user-defined order of normalized workspace keys.
    pub project_order: Vec<String>,
}

impl LeftPaneState {
    /// Tasks needing user attention first, then active, failed, queued, and settled newest-first.
    #[must_use]
    pub fn ordered_tasks(&self) -> Vec<&TaskSummary> {
        let mut tasks: Vec<&TaskSummary> = self.tasks.iter().collect();
        tasks.sort_by_key(|task| {
            let rank = match task.status {
                TaskStatus::Parked => 0,
                TaskStatus::Running => 1,
                TaskStatus::Failed => 2,
                TaskStatus::Queued => 3,
                TaskStatus::Done | TaskStatus::Cancelled => 4,
            };
            (rank, std::cmp::Reverse(task.created_at))
        });
        tasks
    }

    /// Running subagents first, then failed, then settled in reverse-insertion order.
    #[must_use]
    pub fn ordered_subagents(&self) -> Vec<&SubagentSummary> {
        let mut agents: Vec<&SubagentSummary> = self.subagents.iter().rev().collect();
        agents.sort_by_key(|agent| match agent.status {
            SubagentStatus::Running => 0,
            SubagentStatus::Failed => 1,
            SubagentStatus::Completed | SubagentStatus::Cancelled => 2,
        });
        agents
    }

    /// Returns `true` when at least one background task or delegated subagent exists.
    #[must_use]
    pub fn has_tasks_or_subagents(&self) -> bool {
        !self.tasks.is_empty() || !self.subagents.is_empty()
    }

    /// Computes summary counts across all background tasks and delegated subagents.
    #[must_use]
    pub fn task_status_counts(&self) -> SidebarWorkCounts {
        let mut counts = SidebarWorkCounts {
            tasks: self.tasks.len(),
            subagents: self.subagents.len(),
            ..SidebarWorkCounts::default()
        };
        for task in &self.tasks {
            match task.status {
                TaskStatus::Parked | TaskStatus::Failed => counts.attention += 1,
                TaskStatus::Running => counts.running += 1,
                TaskStatus::Queued | TaskStatus::Done | TaskStatus::Cancelled => {}
            }
        }
        for agent in &self.subagents {
            match agent.status {
                SubagentStatus::Running => counts.running += 1,
                SubagentStatus::Failed => counts.attention += 1,
                SubagentStatus::Completed | SubagentStatus::Cancelled => {}
            }
        }
        counts
    }

    /// Effective number of task rows to render in the sidebar before revealing more.
    #[must_use]
    pub fn visible_task_limit(&self) -> usize {
        if self.tasks_display_limit > 0 {
            self.tasks_display_limit
        } else {
            DEFAULT_SIDEBAR_TASK_ROWS
        }
    }

    /// Effective number of subagent rows to render in the sidebar before revealing more.
    #[must_use]
    pub fn visible_subagent_limit(&self) -> usize {
        if self.subagents_display_limit > 0 {
            self.subagents_display_limit
        } else {
            DEFAULT_SIDEBAR_TASK_ROWS
        }
    }

    /// Reveals another batch of background tasks without dropping underlying data.
    pub fn reveal_more_tasks(&mut self) {
        self.tasks_display_limit = self
            .visible_task_limit()
            .saturating_add(DEFAULT_SIDEBAR_TASK_ROWS);
    }

    /// Resets the visible task limit back to [`DEFAULT_SIDEBAR_TASK_ROWS`].
    pub fn reset_task_limit(&mut self) {
        self.tasks_display_limit = 0;
    }

    /// Reveals another batch of delegated subagents without dropping underlying data.
    pub fn reveal_more_subagents(&mut self) {
        self.subagents_display_limit = self
            .visible_subagent_limit()
            .saturating_add(DEFAULT_SIDEBAR_TASK_ROWS);
    }

    /// Resets the visible subagent limit back to [`DEFAULT_SIDEBAR_TASK_ROWS`].
    pub fn reset_subagent_limit(&mut self) {
        self.subagents_display_limit = 0;
    }

    /// Replaces the background task queue list.
    pub fn set_tasks(&mut self, tasks: Vec<TaskSummary>) {
        self.tasks = tasks;
    }

    /// Inserts or updates a delegated subagent entry (mirrors `zeal-tui`'s `QueueDrawerState`).
    pub fn upsert_subagent(&mut self, agent: SubagentSummary) {
        if let Some(existing) = self
            .subagents
            .iter_mut()
            .find(|a| a.agent_id == agent.agent_id)
        {
            *existing = agent;
        } else {
            self.subagents.push(agent);
        }
    }

    /// Replaces the provider/ACP health snapshot list.
    pub fn set_providers(&mut self, providers: Vec<ProviderHealthEntry>) {
        self.providers = providers;
    }

    /// Groups `sessions` that match [`Self::thread_filter`] by workspace root in deterministic
    /// first-seen order.
    #[must_use]
    pub fn sessions_by_workspace<'a>(
        &self,
        sessions: &'a [SessionSummary],
    ) -> Vec<(String, Vec<&'a SessionSummary>)> {
        let mut groups: Vec<(String, Vec<&'a SessionSummary>)> = Vec::new();
        let mut index_by_key: HashMap<String, usize> = HashMap::new();
        let filter = self.thread_filter.trim().to_lowercase();
        for session in sessions.iter().filter(|session| {
            session.title.to_lowercase().contains(&filter)
                || session.workspace_root.to_lowercase().contains(&filter)
        }) {
            let key = normalize_workspace_key(&session.workspace_root);
            if let Some(&idx) = index_by_key.get(&key) {
                groups[idx].1.push(session);
            } else {
                let idx = groups.len();
                index_by_key.insert(key, idx);
                groups.push((session.workspace_root.clone(), vec![session]));
            }
        }
        groups
    }

    /// Closes the thread 3-dots popup menu.
    pub fn close_thread_menu(&mut self) {
        self.thread_menu_session_id = None;
        self.thread_menu_anchor = None;
        self.thread_menu_assign_open = false;
    }

    /// Starts inline renaming for `session_id`, pre-filling `current_title`.
    pub fn start_rename(&mut self, session_id: String, current_title: &str) {
        self.close_thread_menu();
        self.renaming_session_id = Some(session_id);
        self.rename_draft = current_title.to_string();
    }

    /// Cancels any active inline thread rename.
    pub fn cancel_rename(&mut self) {
        self.renaming_session_id = None;
        self.rename_draft.clear();
    }

    /// Returns pinned (non-archived) sessions matching `thread_filter`, ordered most-recent first.
    #[must_use]
    pub fn pinned_sessions<'a>(&self, sessions: &'a [SessionSummary]) -> Vec<&'a SessionSummary> {
        let filter = self.thread_filter.trim().to_lowercase();
        let mut pinned: Vec<&'a SessionSummary> = sessions
            .iter()
            .filter(|s| {
                s.pinned
                    && !s.archived
                    && (s.title.to_lowercase().contains(&filter)
                        || s.workspace_root.to_lowercase().contains(&filter))
            })
            .collect();
        pinned.sort_by_key(|s| std::cmp::Reverse(session_activity_ts(s)));
        pinned
    }

    /// Returns unpinned, non-archived sessions that are not assigned to any project
    /// (empty `workspace_root`), ordered most-recent first.
    #[must_use]
    pub fn unassigned_sessions<'a>(
        &self,
        sessions: &'a [SessionSummary],
    ) -> Vec<&'a SessionSummary> {
        let filter = self.thread_filter.trim().to_lowercase();
        let mut unassigned: Vec<&'a SessionSummary> = sessions
            .iter()
            .filter(|s| {
                !s.pinned
                    && !s.archived
                    && s.workspace_root.trim().is_empty()
                    && s.title.to_lowercase().contains(&filter)
            })
            .collect();
        unassigned.sort_by_key(|s| std::cmp::Reverse(session_activity_ts(s)));
        unassigned
    }

    /// Returns all known non-empty project workspace roots in sidebar order.
    #[must_use]
    pub fn known_projects(
        &self,
        sessions: &[SessionSummary],
        active_workspace: &str,
    ) -> Vec<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut projects: Vec<String> = Vec::new();
        let mut push_ws = |ws: &str| {
            let trimmed = ws.trim();
            if trimmed.is_empty() {
                return;
            }
            let key = normalize_workspace_key(trimmed);
            if seen.insert(key) {
                projects.push(trimmed.to_string());
            }
        };
        for s in sessions {
            push_ws(&s.workspace_root);
        }
        push_ws(active_workspace);
        projects.sort_by_key(|ws_root| {
            let key = normalize_workspace_key(ws_root);
            let pinned = self.pinned_projects.contains(&key);
            let pos = self
                .project_order
                .iter()
                .position(|k| k == &key)
                .unwrap_or(usize::MAX);
            (!pinned, pos)
        });
        projects
    }

    /// Groups unpinned, non-archived sessions matching `thread_filter` by workspace,
    /// ordered most-recent first within each workspace.
    #[must_use]
    pub fn unpinned_sessions_by_workspace<'a>(
        &self,
        sessions: &'a [SessionSummary],
    ) -> Vec<(String, Vec<&'a SessionSummary>)> {
        self.unpinned_sessions_by_workspace_filtered(sessions, |_| true)
    }

    /// Like [`Self::unpinned_sessions_by_workspace`], additionally keeping only sessions
    /// that satisfy `include`.
    #[must_use]
    pub fn unpinned_sessions_by_workspace_filtered<'a>(
        &self,
        sessions: &'a [SessionSummary],
        include: impl Fn(&SessionSummary) -> bool,
    ) -> Vec<(String, Vec<&'a SessionSummary>)> {
        let mut groups: Vec<(String, Vec<&'a SessionSummary>)> = Vec::new();
        let mut index_by_key: HashMap<String, usize> = HashMap::new();
        let filter = self.thread_filter.trim().to_lowercase();
        for session in sessions.iter().filter(|session| {
            !session.pinned
                && !session.archived
                && !session.workspace_root.trim().is_empty()
                && include(session)
                && (session.title.to_lowercase().contains(&filter)
                    || session.workspace_root.to_lowercase().contains(&filter))
        }) {
            let key = normalize_workspace_key(&session.workspace_root);
            if let Some(&idx) = index_by_key.get(&key) {
                groups[idx].1.push(session);
            } else {
                let idx = groups.len();
                index_by_key.insert(key, idx);
                groups.push((session.workspace_root.clone(), vec![session]));
            }
        }
        for (_, items) in &mut groups {
            items.sort_by_key(|s| std::cmp::Reverse(session_activity_ts(s)));
        }
        let order_rank = |ws_root: &str| -> (bool, usize) {
            let key = normalize_workspace_key(ws_root);
            let pinned = self.pinned_projects.contains(&key);
            let pos = self
                .project_order
                .iter()
                .position(|k| k == &key)
                .unwrap_or(usize::MAX);
            (!pinned, pos)
        };
        groups.sort_by_key(|(ws_root, _)| order_rank(ws_root));
        groups
    }

    /// Returns unpinned, non-archived sessions in a single chronological list ordered
    /// by most-recent activity first, keeping only sessions that satisfy `include`.
    #[must_use]
    pub fn unpinned_sessions_by_recent_activity<'a>(
        &self,
        sessions: &'a [SessionSummary],
        include: impl Fn(&SessionSummary) -> bool,
    ) -> Vec<&'a SessionSummary> {
        let filter = self.thread_filter.trim().to_lowercase();
        let mut items: Vec<&'a SessionSummary> = sessions
            .iter()
            .filter(|session| {
                !session.pinned
                    && !session.archived
                    && include(session)
                    && (session.title.to_lowercase().contains(&filter)
                        || session.workspace_root.to_lowercase().contains(&filter))
            })
            .collect();
        items.sort_by_key(|s| std::cmp::Reverse(session_activity_ts(s)));
        items
    }

    /// Opens or retargets the project context menu at a window-space anchor.
    pub fn open_project_menu(&mut self, workspace_root: String, anchor: (i32, i32)) {
        self.close_thread_menu();
        self.project_menu_workspace = Some(workspace_root);
        self.project_menu_anchor = Some(anchor);
    }

    /// Closes any open project 3-dots overflow menu.
    pub fn close_project_menu(&mut self) {
        self.project_menu_workspace = None;
        self.project_menu_anchor = None;
    }

    /// Returns `true` if the project is pinned to the top of the sidebar.
    #[must_use]
    pub fn is_project_pinned(&self, workspace_root: &str) -> bool {
        self.pinned_projects
            .contains(&normalize_workspace_key(workspace_root))
    }

    /// Toggles pin state for a project workspace.
    pub fn toggle_pin_project(&mut self, workspace_root: &str) -> bool {
        let key = normalize_workspace_key(workspace_root);
        if self.pinned_projects.remove(&key) {
            false
        } else {
            self.pinned_projects.insert(key);
            true
        }
    }

    /// Returns the display name for a project (custom renamed label or folder basename).
    #[must_use]
    pub fn project_display_name(&self, workspace_root: &str) -> String {
        let key = normalize_workspace_key(workspace_root);
        if let Some(custom) = self.project_display_names.get(&key)
            && !custom.trim().is_empty()
        {
            return sanitize_single_line(custom);
        }
        let base = std::path::Path::new(workspace_root)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| workspace_root.to_string());
        sanitize_single_line(&base)
    }

    /// Begins inline renaming for `workspace_root`.
    pub fn start_project_rename(&mut self, workspace_root: String, current_name: &str) {
        self.close_project_menu();
        self.close_thread_menu();
        self.renaming_session_id = None;
        self.renaming_project_workspace = Some(workspace_root);
        self.project_rename_draft = current_name.to_string();
    }

    /// Cancels any active inline project rename.
    pub fn cancel_project_rename(&mut self) {
        self.renaming_project_workspace = None;
        self.project_rename_draft.clear();
    }

    /// Commits the active inline project rename, resetting to folder basename if blank.
    pub fn commit_project_rename(&mut self) {
        if let Some(ws_root) = self.renaming_project_workspace.take() {
            let key = normalize_workspace_key(&ws_root);
            let trimmed = self.project_rename_draft.trim().to_string();
            if trimmed.is_empty() {
                self.project_display_names.remove(&key);
            } else {
                self.project_display_names.insert(key, trimmed);
            }
        }
        self.project_rename_draft.clear();
    }

    /// Returns `true` if the project's chat list is collapsed.
    #[must_use]
    pub fn is_project_collapsed(&self, workspace_root: &str) -> bool {
        self.collapsed_projects
            .contains(&normalize_workspace_key(workspace_root))
    }

    /// Toggles collapsed state for a project.
    pub fn toggle_project_collapsed(&mut self, workspace_root: &str) -> bool {
        let key = normalize_workspace_key(workspace_root);
        if self.collapsed_projects.remove(&key) {
            false
        } else {
            self.collapsed_projects.insert(key);
            true
        }
    }

    /// Moves `from_ws` to the position of `target_index` in the visible project list.
    pub fn reorder_project(
        &mut self,
        current_order: &[String],
        from_ws: &str,
        target_index: usize,
    ) {
        let mut keys: Vec<String> = current_order
            .iter()
            .map(|w| normalize_workspace_key(w))
            .collect();
        let from_key = normalize_workspace_key(from_ws);
        let Some(old_idx) = keys.iter().position(|k| k == &from_key) else {
            return;
        };
        let item = keys.remove(old_idx);
        let insert_idx = target_index.min(keys.len());
        keys.insert(insert_idx, item);
        self.project_order = keys;
    }

    /// Carries pin, name, collapse state and position over to a project's new folder.
    pub fn move_project(&mut self, from: &str, to: &str) {
        let (from, to) = (normalize_workspace_key(from), normalize_workspace_key(to));
        if self.pinned_projects.remove(&from) {
            self.pinned_projects.insert(to.clone());
        }
        if self.collapsed_projects.remove(&from) {
            self.collapsed_projects.insert(to.clone());
        }
        if let Some(name) = self.project_display_names.remove(&from) {
            self.project_display_names.insert(to.clone(), name);
        }
        if let Some(entry) = self.project_order.iter_mut().find(|key| **key == from) {
            *entry = to;
        }
    }

    /// Removes local UI metadata for a deleted project.
    pub fn forget_project(&mut self, workspace_root: &str) {
        let key = normalize_workspace_key(workspace_root);
        self.pinned_projects.remove(&key);
        self.project_display_names.remove(&key);
        self.collapsed_projects.remove(&key);
        self.project_order.retain(|k| k != &key);
        if self
            .project_menu_workspace
            .as_deref()
            .is_some_and(|w| normalize_workspace_key(w) == key)
        {
            self.close_project_menu();
        }
        if self
            .renaming_project_workspace
            .as_deref()
            .is_some_and(|w| normalize_workspace_key(w) == key)
        {
            self.cancel_project_rename();
        }
    }

    fn matching_archived_sessions<'a>(
        &self,
        sessions: &'a [SessionSummary],
    ) -> Vec<&'a SessionSummary> {
        let filter = self.thread_filter.trim().to_lowercase();
        sessions
            .iter()
            .filter(|s| {
                s.archived
                    && (s.title.to_lowercase().contains(&filter)
                        || s.workspace_root.to_lowercase().contains(&filter))
            })
            .collect()
    }

    /// Returns archived sessions matching `thread_filter`, ordered most-recent first.
    #[must_use]
    pub fn archived_sessions<'a>(&self, sessions: &'a [SessionSummary]) -> Vec<&'a SessionSummary> {
        let mut archived = self.matching_archived_sessions(sessions);
        archived.sort_by_key(|s| std::cmp::Reverse(session_activity_ts(s)));
        archived
    }

    /// Returns archived sessions matching `thread_filter`, ordered oldest first
    /// (using session ID for equal recency timestamps) so the newest
    /// chats sit closest to the bottom-anchored `Archived` header.
    #[must_use]
    pub(crate) fn archived_sessions_oldest_first<'a>(
        &self,
        sessions: &'a [SessionSummary],
    ) -> Vec<&'a SessionSummary> {
        let mut archived = self.matching_archived_sessions(sessions);
        archived.sort_by_key(|s| (session_activity_ts(s), &s.session_id));
        archived
    }

    /// Builds a `CancelTask` command for `task_id`.
    #[must_use]
    pub fn build_cancel_task_command(task_id: &str) -> ClientCommand {
        ClientCommand::CancelTask {
            task_id: task_id.to_string(),
        }
    }
}

/// Effective last-activity unix timestamp for a session summary.
#[must_use]
pub const fn session_activity_ts(session: &SessionSummary) -> i64 {
    if session.last_message_at > 0 {
        session.last_message_at
    } else {
        session.created_at
    }
}

/// Width budget used to clamp the floating project menu inside the window.
pub const PROJECT_MENU_WIDTH_PX: f32 = 186.0;
/// Height budget used to clamp the floating project menu inside the window.
pub const PROJECT_MENU_HEIGHT_PX: f32 = 172.0;

/// Computes clamped `(left, top)` window coordinates for the project menu near `anchor`.
#[must_use]
pub fn project_menu_position(
    anchor: (i32, i32),
    window_width: f32,
    window_height: f32,
) -> (f32, f32) {
    let left_max = (window_width - PROJECT_MENU_WIDTH_PX - 12.0).max(8.0);
    let left_px = (anchor.0 as f32 + 8.0).clamp(8.0, left_max);
    let top_max = (window_height - PROJECT_MENU_HEIGHT_PX - 12.0).max(8.0);
    let top_min = 48.0_f32.min(top_max);
    let top_px = (anchor.1 as f32 - 8.0).clamp(top_min, top_max);
    (left_px, top_px)
}

pub(crate) type ProjectHeaderBounds = (String, f32, f32, f32, f32);
pub(crate) type SidebarBounds = (f32, f32, f32, f32);

/// Returns the workspace root of the visible project header containing `(x, y)`.
#[must_use]
pub fn hit_test_project_header(
    headers: &[ProjectHeaderBounds],
    clip: Option<SidebarBounds>,
    x: f32,
    y: f32,
) -> Option<&str> {
    if let Some((cx, cy, cw, ch)) = clip
        && (x < cx || x > cx + cw || y < cy || y > cy + ch)
    {
        return None;
    }
    headers
        .iter()
        .find(|(_, hx, hy, hw, hh)| x >= *hx && x <= hx + hw && y >= *hy && y <= hy + hh)
        .map(|(ws, _, _, _, _)| ws.as_str())
}

/// Maximum height of the expanded bottom-anchored archived chat list.
pub const MAX_ARCHIVED_LIST_HEIGHT_PX: f32 = 220.0;
/// Minimum height reserved for the project/thread scroller when the window is short.
pub const MIN_PROJECTS_HEIGHT_PX: f32 = 96.0;

/// Computes the target height of the expanded archived chat list so it grows
/// independently and leaves the project scroller usable in short windows.
#[must_use]
pub fn archived_list_height(count: usize, row_h: f32, available_lists_h: f32) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let content_h = (count as f32) * (row_h + 2.0);
    let avail = available_lists_h.max(0.0);
    let max_h = (avail - MIN_PROJECTS_HEIGHT_PX)
        .min(avail * 0.45)
        .min(MAX_ARCHIVED_LIST_HEIGHT_PX)
        .max(row_h);
    content_h.min(max_h)
}

/// Formats elapsed time since `timestamp` relative to `now_unix` (`now`, `5m`, `1h`, `2d`).
#[must_use]
pub fn format_relative_time(timestamp: i64, now_unix: i64) -> String {
    let elapsed = now_unix.saturating_sub(timestamp).max(0);
    if elapsed < 60 {
        "now".to_string()
    } else if elapsed < 3600 {
        format!("{}m", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{}h", elapsed / 3600)
    } else {
        format!("{}d", elapsed / 86_400)
    }
}

/// Whether a subagent is still at work.
#[must_use]
pub fn is_running(agent: &SubagentSummary) -> bool {
    agent.status.is_running()
}

pub(crate) fn normalize_workspace_key(path: &str) -> String {
    let norm = path.replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(windows) {
        norm.to_ascii_lowercase()
    } else {
        norm
    }
}

/// Computes the horizontal scroll offset for the right-pane tab strip so the
/// active tab range `[active.start, active.end)` remains visible within
/// `width` logical pixels.
#[must_use]
pub fn tab_strip_offset(width: f32, active: std::ops::Range<f32>, offset: f32) -> f32 {
    let width = width.max(0.0);
    let mut next = offset.max(0.0);
    let active_len = (active.end - active.start).max(0.0);
    if active_len >= width {
        return active.start.max(0.0);
    }
    if active.end > next + width {
        next = active.end - width;
    }
    if active.start < next {
        next = active.start;
    }
    next.max(0.0)
}

/// Computes the shortest distinguishing suffix for each open file path when
/// multiple `Files` tabs share the same basename.
fn shortest_unique_filename(path: &str, all_paths: &[&str]) -> String {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    let Some(&base) = parts.last() else {
        return path.to_string();
    };
    let same_base: Vec<Vec<&str>> = all_paths
        .iter()
        .filter(|other| **other != path)
        .map(|other| {
            other
                .split(['/', '\\'])
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|other_parts| other_parts.last().copied() == Some(base))
        .collect();
    if same_base.is_empty() {
        return base.to_string();
    }
    for take in 2..=parts.len() {
        let candidate = &parts[parts.len() - take..];
        let collides = same_base
            .iter()
            .any(|other| other.len() >= take && &other[other.len() - take..] == candidate);
        if !collides {
            return candidate.join("/");
        }
    }
    parts.join("/")
}

/// Consistent human-readable base label for a right-pane tool kind.
#[must_use]
pub const fn right_pane_tab_base_label(tab: RightPaneTab) -> &'static str {
    match tab {
        RightPaneTab::Diffs => "Review",
        RightPaneTab::Files => "Files",
        RightPaneTab::Terminal => "Terminal",
        RightPaneTab::Browser => "Browser",
        RightPaneTab::SideChat => "Side Chat",
        RightPaneTab::Pull => "PR",
        RightPaneTab::Checkpoints => "History",
    }
}

/// Width of the draggable gutter between two split right-pane tools.
pub const SPLIT_GUTTER_PX: f32 = 8.0;

/// Extra spare width required to enter split view (prevents resize oscillation).
pub const SPLIT_ENTER_SPARE_PX: f32 = 24.0;

/// Minimum usable logical width for one right-pane tool cell.
#[must_use]
pub const fn tool_min_width(tab: RightPaneTab) -> f32 {
    match tab {
        RightPaneTab::Pull | RightPaneTab::Diffs | RightPaneTab::Browser => 360.0,
        RightPaneTab::Files
        | RightPaneTab::SideChat
        | RightPaneTab::Terminal
        | RightPaneTab::Checkpoints => 320.0,
    }
}

/// Returns the minimum logical width required to show `left` and `right` side by side,
/// applying hysteresis (`+ SPLIT_ENTER_SPARE_PX`) when entering split view.
#[must_use]
pub fn split_required_width(left: RightPaneTab, right: RightPaneTab, currently_split: bool) -> f32 {
    let base = tool_min_width(left) + tool_min_width(right) + SPLIT_GUTTER_PX;
    if currently_split {
        base
    } else {
        base + SPLIT_ENTER_SPARE_PX
    }
}

/// Returns `true` when two tools fit side by side inside `inner_width` using
/// hysteresis (`enter = min_l + min_r + gutter + 24`, `exit = min_l + min_r + gutter`).
#[must_use]
pub fn can_show_split(
    left: RightPaneTab,
    right: RightPaneTab,
    inner_width: f32,
    currently_split: bool,
) -> bool {
    inner_width >= split_required_width(left, right, currently_split)
}

/// Action represented by one row in the right-pane `Split with…` menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMenuAction {
    SingleView,
    SplitWith(u64),
}

/// Pure row description for the right-pane `Split with…` menu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitMenuItem {
    pub action: SplitMenuAction,
    /// True on the single row representing the currently visible mode or pair.
    pub active: bool,
    /// False when the pane is too narrow to show this split pair.
    pub enabled: bool,
    /// Required pane width in logical px when `!enabled`.
    pub required_width: Option<f32>,
}

/// Computes the pixel widths `(left_w, right_w)` for a visible split pair,
/// clamping both sides to their per-tool minima.
#[must_use]
pub fn split_cell_widths(
    left: RightPaneTab,
    right: RightPaneTab,
    inner_width: f32,
    fraction: f32,
) -> (f32, f32) {
    let avail = (inner_width - SPLIT_GUTTER_PX).max(0.0);
    let min_l = tool_min_width(left);
    let min_r = tool_min_width(right);
    if avail <= min_l + min_r {
        let half = (avail * 0.5).floor();
        return (half, (avail - half).max(0.0));
    }
    let max_l = avail - min_r;
    let left_w = (avail * fraction.clamp(0.1, 0.9))
        .clamp(min_l, max_l)
        .floor();
    (left_w, (avail - left_w).max(min_r))
}

/// Reserved width inside the tab bar for the overflow (`▾`), split, and `+` buttons,
/// gaps, and outer padding.
pub const TAB_BAR_CONTROLS_RESERVE_PX: f32 = 112.0;

/// Space reserved for optional terminal quick actions when a terminal is active.
pub const TAB_BAR_TERMINAL_ACTIONS_RESERVE_PX: f32 = 104.0;

/// Returns the scrollable viewport width left for tabs after reserving fixed
/// overflow and `+` controls so the active tab's close button never collides.
#[must_use]
pub fn tab_strip_viewport_width(pane_width: f32, has_terminal_actions: bool) -> f32 {
    let reserve = TAB_BAR_CONTROLS_RESERVE_PX
        + if has_terminal_actions {
            TAB_BAR_TERMINAL_ACTIONS_RESERVE_PX
        } else {
            0.0
        };
    (pane_width - reserve).max(0.0)
}

#[derive(Debug)]
pub(crate) struct PullTab {
    pub key: zeal_protocol::PullKey,
    pub section: zeal_protocol::PullTabSection,
    pub request_id: u64,
    pub summary: Option<Box<zeal_protocol::PullTabSummary>>,
    pub expanded_file: Option<usize>,
    pub page: Option<Result<zeal_protocol::PullTabPage, String>>,
}

/// Aggregate state for the tabbed Right Pane, including per-session terminals
/// and ID-keyed multi-instance tabs for Terminal, Side Chat, Files, and Review.
#[derive(Debug)]
pub struct RightPaneState {
    pub active_tab: RightPaneTab,
    /// Distinct tab kinds currently open (synced with `tab_entries`).
    pub open_tabs: Vec<RightPaneTab>,
    /// Ordered open tab instances in the right pane's tab strip.
    pub tab_entries: Vec<RightPaneTabEntry>,
    /// Currently active (focused) tab instance ID (if any).
    pub active_tab_id: Option<u64>,
    next_tab_id: u64,
    /// Whether the right pane is showing the centered tool launcher list instead
    /// of an open tab's view (e.g. on initial open or after clicking `+`).
    pub launcher_open: bool,
    /// Compact floating tool chooser popover state.
    pub tool_chooser: ToolChooserState,
    /// Whether the keyboard-accessible tab overflow menu is open.
    pub tab_overflow_open: bool,
    /// Highlighted row in the open tab overflow menu.
    pub tab_overflow_selected: usize,
    /// Current horizontal scroll offset (logical px) for the tab strip.
    pub tab_strip_offset_px: f32,
    /// When true, the user explicitly chose single view until re-splitting.
    pub single_view_preference: bool,
    /// Active or retained split pair `(left_id, right_id)` with stable order.
    pub split_pair: Option<(u64, u64)>,
    /// Whether the last layout pass actually rendered both split tools.
    pub last_split_visible: bool,
    /// Most recently focused distinct tab ID, used for automatic pairing.
    pub last_distinct_tab_id: Option<u64>,
    /// Per-pair divider fraction (`left_width / (inner_width - gutter)`).
    pub split_divider_fractions: HashMap<(u64, u64), f32>,
    /// Whether the `Split with…` popover is open.
    pub split_menu_open: bool,
    /// Highlighted row in the open `Split with…` popover.
    pub split_menu_selected: usize,
    /// Suppresses immediate re-pairing after closing one member of a split pair.
    suppress_auto_split_after_close: bool,
    pub checkpoints: CheckpointsPanelState,
    /// ID-keyed per-tab state for repeatable tools (never swapped on focus).
    side_chats: HashMap<u64, SideChatPanelState>,
    pub(crate) pull_tabs: HashMap<u64, PullTab>,
    files_map: HashMap<u64, FileViewerState>,
    diffs_map: HashMap<u64, DiffPanelState>,
    /// Legacy/fallback owners used when no tab of that kind is open (e.g. legacy replay).
    default_side_chat: SideChatPanelState,
    default_files: FileViewerState,
    default_diffs: DiffPanelState,
    pub terminals: HashMap<String, TerminalScreen>,
    pub terminal_scrollback_limit: usize,
    pub browser: BrowserView,
    /// Which output each terminal screen shows.
    terminal_positions: HashMap<String, TerminalPosition>,
}

impl Default for RightPaneState {
    fn default() -> Self {
        Self {
            active_tab: RightPaneTab::default(),
            open_tabs: Vec::new(),
            tab_entries: Vec::new(),
            active_tab_id: None,
            next_tab_id: 1,
            launcher_open: true,
            tool_chooser: ToolChooserState::default(),
            tab_overflow_open: false,
            tab_overflow_selected: 0,
            tab_strip_offset_px: 0.0,
            single_view_preference: false,
            split_pair: None,
            last_split_visible: false,
            last_distinct_tab_id: None,
            split_divider_fractions: HashMap::new(),
            split_menu_open: false,
            split_menu_selected: 0,
            suppress_auto_split_after_close: false,
            checkpoints: CheckpointsPanelState::default(),
            side_chats: HashMap::new(),
            pull_tabs: HashMap::new(),
            files_map: HashMap::new(),
            diffs_map: HashMap::new(),
            default_side_chat: SideChatPanelState::default(),
            default_files: FileViewerState::default(),
            default_diffs: DiffPanelState::default(),
            terminals: HashMap::new(),
            terminal_scrollback_limit: crate::terminal_model::DEFAULT_SCROLLBACK_LEN,
            browser: BrowserView::default(),
            terminal_positions: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TerminalPosition {
    terminal_id: u64,
    output_seq: u64,
}

impl RightPaneState {
    fn sync_open_tabs(&mut self) {
        self.open_tabs.clear();
        for entry in &self.tab_entries {
            if !self.open_tabs.contains(&entry.kind) {
                self.open_tabs.push(entry.kind);
            }
        }
    }

    fn init_tab_state(&mut self, entry: RightPaneTabEntry) {
        match entry.kind {
            RightPaneTab::SideChat => {
                self.side_chats
                    .entry(entry.id)
                    .or_insert_with(|| SideChatPanelState::new_thread(new_side_thread_id()));
            }
            RightPaneTab::Files => {
                self.files_map.entry(entry.id).or_default();
            }
            RightPaneTab::Diffs => {
                self.diffs_map.entry(entry.id).or_default();
            }
            RightPaneTab::Pull
            | RightPaneTab::Terminal
            | RightPaneTab::Checkpoints
            | RightPaneTab::Browser => {}
        }
    }

    /// Returns the Side Chat state owned by tab `id`.
    #[must_use]
    pub fn side(&self, id: u64) -> Option<&SideChatPanelState> {
        self.side_chats.get(&id)
    }

    /// Returns mutable Side Chat state owned by tab `id`.
    pub fn side_mut(&mut self, id: u64) -> Option<&mut SideChatPanelState> {
        self.side_chats.get_mut(&id)
    }

    /// Returns the Files state owned by tab `id`.
    #[must_use]
    pub fn files(&self, id: u64) -> Option<&FileViewerState> {
        self.files_map.get(&id)
    }

    /// Returns mutable Files state owned by tab `id`.
    pub fn files_mut(&mut self, id: u64) -> Option<&mut FileViewerState> {
        self.files_map.get_mut(&id)
    }

    /// Returns the Review/Diff state owned by tab `id`.
    #[must_use]
    pub fn diffs(&self, id: u64) -> Option<&DiffPanelState> {
        self.diffs_map.get(&id)
    }

    /// Returns mutable Review/Diff state owned by tab `id`.
    pub fn diffs_mut(&mut self, id: u64) -> Option<&mut DiffPanelState> {
        self.diffs_map.get_mut(&id)
    }

    /// Active Side Chat tab ID, if the active tab is a Side Chat.
    #[must_use]
    pub fn active_side_tab_id(&self) -> Option<u64> {
        self.active_entry()
            .filter(|e| e.kind == RightPaneTab::SideChat)
            .map(|e| e.id)
    }

    /// Active Files tab ID, if the active tab is Files.
    #[must_use]
    pub fn active_files_tab_id(&self) -> Option<u64> {
        self.active_entry()
            .filter(|e| e.kind == RightPaneTab::Files)
            .map(|e| e.id)
    }

    /// Active Review tab ID, if the active tab is Review.
    #[must_use]
    pub fn active_diffs_tab_id(&self) -> Option<u64> {
        self.active_entry()
            .filter(|e| e.kind == RightPaneTab::Diffs)
            .map(|e| e.id)
    }

    /// Returns the active Side Chat state, or the legacy default thread.
    #[must_use]
    pub fn active_side(&self) -> &SideChatPanelState {
        self.active_side_tab_id()
            .and_then(|id| self.side_chats.get(&id))
            .unwrap_or(&self.default_side_chat)
    }

    /// Returns mutable active Side Chat state, or the legacy default thread.
    pub fn active_side_mut(&mut self) -> &mut SideChatPanelState {
        if let Some(id) = self.active_side_tab_id()
            && self.side_chats.contains_key(&id)
        {
            return self
                .side_chats
                .get_mut(&id)
                .unwrap_or(&mut self.default_side_chat);
        }
        &mut self.default_side_chat
    }

    /// Returns the active Files state, or the fallback state if none is active.
    #[must_use]
    pub fn active_files(&self) -> &FileViewerState {
        self.active_files_tab_id()
            .and_then(|id| self.files_map.get(&id))
            .unwrap_or(&self.default_files)
    }

    /// Returns mutable active Files state, or the fallback state if none is active.
    pub fn active_files_mut(&mut self) -> &mut FileViewerState {
        if let Some(id) = self.active_files_tab_id()
            && self.files_map.contains_key(&id)
        {
            return self
                .files_map
                .get_mut(&id)
                .unwrap_or(&mut self.default_files);
        }
        &mut self.default_files
    }

    /// Returns the active Review state, or the fallback state if none is active.
    #[must_use]
    pub fn active_diffs(&self) -> &DiffPanelState {
        self.active_diffs_tab_id()
            .and_then(|id| self.diffs_map.get(&id))
            .unwrap_or(&self.default_diffs)
    }

    /// Returns mutable active Review state, or the fallback state if none is active.
    pub fn active_diffs_mut(&mut self) -> &mut DiffPanelState {
        if let Some(id) = self.active_diffs_tab_id()
            && self.diffs_map.contains_key(&id)
        {
            return self
                .diffs_map
                .get_mut(&id)
                .unwrap_or(&mut self.default_diffs);
        }
        &mut self.default_diffs
    }

    /// Iterates mutably over all open Review tabs plus the fallback state.
    pub fn iter_diffs_mut(&mut self) -> impl Iterator<Item = &mut DiffPanelState> {
        std::iter::once(&mut self.default_diffs).chain(self.diffs_map.values_mut())
    }

    /// Returns all open Side Chat tab `(id, instance)` pairs in strip order.
    #[must_use]
    pub fn side_chat_tabs(&self) -> Vec<(u64, u32)> {
        self.tab_entries
            .iter()
            .filter(|e| e.kind == RightPaneTab::SideChat)
            .map(|e| (e.id, e.instance))
            .collect()
    }

    /// Returns the running `(owner_tab_id, question_seq)` across this session's side chats.
    #[must_use]
    pub fn running_side_chat(&self) -> Option<(Option<u64>, u64)> {
        for entry in &self.tab_entries {
            if entry.kind == RightPaneTab::SideChat
                && let Some(side) = self.side_chats.get(&entry.id)
                && let Some(seq) = side.running_question_seq()
            {
                return Some((Some(entry.id), seq));
            }
        }
        self.default_side_chat
            .running_question_seq()
            .map(|seq| (None, seq))
    }

    /// Returns `true` if any side chat in this session is currently sending or streaming.
    #[must_use]
    pub fn is_any_side_chat_busy(&self) -> bool {
        self.default_side_chat.is_streaming() || self.side_chats.values().any(|s| s.is_streaming())
    }

    /// Returns the owner tab ID of a running side chat, or `None` if busy in legacy/no tab.
    #[must_use]
    pub fn busy_side_chat_tab(&self) -> Option<u64> {
        self.tab_entries
            .iter()
            .filter(|e| e.kind == RightPaneTab::SideChat)
            .find(|e| self.side_chats.get(&e.id).is_some_and(|s| s.is_streaming()))
            .map(|e| e.id)
    }

    /// Returns the tab ID owning `thread_id` (or the default Side Chat tab when `None`).
    #[must_use]
    pub fn side_tab_id_for_thread(&self, thread_id: Option<&str>) -> Option<u64> {
        match thread_id {
            Some(tid) => self
                .side_chats
                .iter()
                .find(|(_, side)| side.thread_id.as_deref() == Some(tid))
                .map(|(id, _)| *id),
            None => self
                .side_chats
                .iter()
                .find(|(_, side)| side.thread_id.is_none())
                .map(|(id, _)| *id),
        }
    }

    /// Routes a `SideChatQuestion` to its exact thread owner.
    /// Returns `true` if a live owner received it; dropped if the owner tab closed.
    pub fn route_side_question(
        &mut self,
        seq: u64,
        content: String,
        fresh: bool,
        thread_id: Option<String>,
    ) -> bool {
        match thread_id {
            Some(tid) => {
                if let Some(side) = self
                    .side_chats
                    .values_mut()
                    .find(|s| s.thread_id.as_deref() == Some(tid.as_str()))
                {
                    side.push_question(seq, content, fresh);
                    true
                } else {
                    false
                }
            }
            None => {
                self.default_side_chat.push_question(seq, content, fresh);
                true
            }
        }
    }

    /// Routes a `SideChatAnswer` to whichever live owner holds `question_seq`.
    /// Never donates a late reply to another tab after its owner closed.
    pub fn route_side_answer(
        &mut self,
        question_seq: u64,
        content: String,
        error: Option<String>,
    ) -> bool {
        if let Some(side) = self
            .side_chats
            .values_mut()
            .find(|s| s.owns_question(question_seq))
        {
            side.apply_answer(question_seq, content, error);
            return true;
        }
        if self.default_side_chat.owns_question(question_seq) {
            self.default_side_chat
                .apply_answer(question_seq, content, error);
            return true;
        }
        false
    }

    /// Routes a `SideChatPromoted` event to whichever live owner holds `question_seq`.
    pub fn route_side_promoted(&mut self, question_seq: u64) -> bool {
        if let Some(side) = self
            .side_chats
            .values_mut()
            .find(|s| s.owns_question(question_seq))
        {
            side.mark_promoted(question_seq);
            return true;
        }
        if self.default_side_chat.owns_question(question_seq) {
            self.default_side_chat.mark_promoted(question_seq);
            return true;
        }
        false
    }

    /// Clears transcript entries across all side chats (used on same-session replay).
    pub fn clear_all_side_entries(&mut self) {
        self.default_side_chat.clear();
        for side in self.side_chats.values_mut() {
            side.clear();
        }
    }

    /// Restores any pending side-chat draft after a `CommandRejected` event.
    pub fn restore_refused_side_question(&mut self) {
        for side in std::iter::once(&mut self.default_side_chat).chain(self.side_chats.values_mut())
        {
            side.restore_unconfirmed();
        }
    }

    /// Pins every open side chat tab that has not chosen a target yet to `default`.
    pub fn pin_side_targets(&mut self, default: &SideChatTarget) {
        for side in self.side_chats.values_mut() {
            side.target.get_or_insert_with(|| default.clone());
        }
    }

    fn next_instance_number(&self, kind: RightPaneTab) -> u32 {
        let used: HashSet<u32> = self
            .tab_entries
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.instance)
            .collect();
        let mut n = 1u32;
        while used.contains(&n) {
            n += 1;
        }
        n
    }

    /// Captures the current tab, launcher, and split state so temporary overlays
    /// (such as GitHub PR Review) can restore it without altering tab state or diffs.
    #[must_use]
    pub fn capture_view_snapshot(&self) -> RightPaneViewSnapshot {
        RightPaneViewSnapshot {
            active_tab_id: self.active_tab_id,
            active_tab: self.active_tab,
            launcher_open: self.launcher_open,
            split_pair: self.split_pair,
            single_view_preference: self.single_view_preference,
        }
    }

    /// Restores a previously captured [`RightPaneViewSnapshot`], keeping only tab
    /// IDs that still exist in `tab_entries`.
    pub fn restore_view_snapshot(&mut self, snapshot: RightPaneViewSnapshot) {
        self.launcher_open = snapshot.launcher_open;
        self.single_view_preference = snapshot.single_view_preference;
        let has_id = |id: u64| self.tab_entries.iter().any(|e| e.id == id);
        if let Some(id) = snapshot.active_tab_id.filter(|id| has_id(*id)) {
            self.active_tab_id = Some(id);
            if let Some(entry) = self.tab_entries.iter().find(|e| e.id == id) {
                self.active_tab = entry.kind;
            }
        } else if snapshot.active_tab_id.is_none() {
            self.active_tab_id = None;
            self.active_tab = snapshot.active_tab;
        }
        self.split_pair = snapshot
            .split_pair
            .filter(|(l, r)| l != r && has_id(*l) && has_id(*r));
    }

    /// Returns `true` when at least one open tab can be restored.
    #[must_use]
    pub fn has_restorable_content(&self) -> bool {
        !self.tab_entries.is_empty()
    }

    /// Opens the compact tool chooser popover, closing other right-pane menus.
    pub fn open_tool_chooser(&mut self, anchor: ToolChooserAnchor) {
        self.split_menu_open = false;
        self.tab_overflow_open = false;
        self.tool_chooser.open(anchor);
    }

    /// Closes the compact tool chooser popover if open, returning whether state changed.
    pub fn close_tool_chooser(&mut self) -> bool {
        self.tool_chooser.close()
    }

    /// Opens `tab` in the right pane's tab strip (focusing the active or first
    /// existing instance if already open, or creating one) and switches away
    /// from the launcher.
    pub fn open_tab(&mut self, tab: RightPaneTab) {
        let _ = self.tool_chooser.close();
        if let Some(active) = self.active_entry()
            && active.kind == tab
        {
            self.launcher_open = false;
            self.suppress_auto_split_after_close = false;
            return;
        }
        if let Some(existing) = self.tab_entries.iter().find(|e| e.kind == tab).copied() {
            self.activate_tab_id(existing.id);
        } else {
            self.open_new_tab(tab);
        }
    }

    /// Opens a fresh tab instance for `tab` when `tab.allows_multiple()`, or
    /// focuses the existing tab for singleton kinds (`Checkpoints`, `Browser`).
    pub fn open_new_tab(&mut self, tab: RightPaneTab) -> u64 {
        let _ = self.tool_chooser.close();
        if !tab.allows_multiple()
            && let Some(existing) = self.tab_entries.iter().find(|e| e.kind == tab).copied()
        {
            self.activate_tab_id(existing.id);
            return existing.id;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let instance = self.next_instance_number(tab);
        let entry = RightPaneTabEntry {
            id,
            kind: tab,
            instance,
        };
        self.tab_entries.push(entry);
        if let Some(prev) = self.active_tab_id
            && prev != id
        {
            self.last_distinct_tab_id = Some(prev);
            if let Some((l, r)) = self.split_pair {
                if prev == l {
                    self.split_pair = Some((id, r));
                } else if prev == r {
                    self.split_pair = Some((l, id));
                }
            }
        }
        self.active_tab_id = Some(id);
        self.active_tab = tab;
        self.launcher_open = false;
        self.suppress_auto_split_after_close = false;
        self.init_tab_state(entry);
        self.sync_open_tabs();
        id
    }

    /// Activates an already-open tab instance by its unique `id`.
    pub fn activate_tab_id(&mut self, id: u64) {
        let Some(entry) = self.tab_entries.iter().find(|e| e.id == id).copied() else {
            return;
        };
        let _ = self.tool_chooser.close();
        let prev = self.active_tab_id;
        if prev != Some(id) {
            if let Some(p) = prev {
                self.last_distinct_tab_id = Some(p);
            }
            if let Some((l, r)) = self.split_pair
                && !self.suppress_auto_split_after_close
            {
                if id == l || id == r {
                    // Already visible partner: just move focus, keep order stable.
                } else if prev == Some(l) {
                    self.split_pair = Some((id, r));
                } else {
                    self.split_pair = Some((l, id));
                }
            }
        }
        self.active_tab_id = Some(id);
        self.active_tab = entry.kind;
        self.launcher_open = false;
        self.suppress_auto_split_after_close = false;
    }

    /// Shows the tool launcher list while keeping any currently open tabs intact.
    pub fn show_launcher(&mut self) {
        self.launcher_open = true;
    }

    /// Closes the active (or first) tab of kind `tab`.
    pub fn close_tab(&mut self, tab: RightPaneTab) {
        let target_id = self
            .active_tab_id
            .filter(|id| {
                self.tab_entries
                    .iter()
                    .any(|e| e.id == *id && e.kind == tab)
            })
            .or_else(|| {
                self.tab_entries
                    .iter()
                    .find(|e| e.kind == tab)
                    .map(|e| e.id)
            });
        if let Some(id) = target_id {
            let _ = self.close_tab_id(id);
        }
    }

    /// Closes the specific tab instance `id`, returning the removed entry.
    pub fn close_tab_id(&mut self, id: u64) -> Option<RightPaneTabEntry> {
        let pos = self.tab_entries.iter().position(|e| e.id == id)?;
        let was_active = self.active_tab_id == Some(id);
        let pair_survivor = self.split_pair.and_then(|(l, r)| {
            if l == id {
                Some(r)
            } else if r == id {
                Some(l)
            } else {
                None
            }
        });
        let removed = self.tab_entries.remove(pos);
        self.side_chats.remove(&id);
        self.pull_tabs.remove(&id);
        self.files_map.remove(&id);
        self.diffs_map.remove(&id);
        self.split_divider_fractions
            .retain(|(l, r), _| *l != id && *r != id);
        if self.last_distinct_tab_id == Some(id) {
            self.last_distinct_tab_id = None;
        }
        if pair_survivor.is_some() {
            self.split_pair = None;
            self.last_split_visible = false;
            self.suppress_auto_split_after_close = true;
        }
        if was_active {
            self.active_tab_id = None;
        }
        self.sync_open_tabs();
        if self.tab_entries.is_empty() {
            self.launcher_open = true;
            self.active_tab_id = None;
            self.split_pair = None;
            self.last_split_visible = false;
            self.suppress_auto_split_after_close = false;
        } else if let Some(survivor) = pair_survivor
            && let Some(entry) = self.tab_entries.iter().find(|e| e.id == survivor).copied()
        {
            self.active_tab_id = Some(entry.id);
            self.active_tab = entry.kind;
        } else if was_active {
            let next = self.tab_entries[pos.min(self.tab_entries.len() - 1)];
            self.active_tab_id = Some(next.id);
            self.active_tab = next.kind;
        }
        Some(removed)
    }

    /// Computes which one or two tab IDs are visible inside `inner_width`.
    pub fn visible_pair(&mut self, inner_width: f32) -> (Option<u64>, Option<u64>) {
        if self.launcher_open || self.tab_entries.is_empty() {
            self.last_split_visible = false;
            return (None, None);
        }
        let Some(active_id) = self.active_tab_id else {
            self.last_split_visible = false;
            return (None, None);
        };
        if !self.tab_entries.iter().any(|e| e.id == active_id) {
            self.last_split_visible = false;
            return (None, None);
        }
        if self.single_view_preference || self.suppress_auto_split_after_close {
            self.last_split_visible = false;
            return (Some(active_id), None);
        }

        let exists = |id: u64| self.tab_entries.iter().any(|e| e.id == id);
        let candidate = match self.split_pair {
            Some((l, r)) if exists(l) && exists(r) && (l == active_id || r == active_id) => {
                Some((l, r))
            }
            _ => {
                let partner = self
                    .last_distinct_tab_id
                    .filter(|&p| p != active_id && exists(p))
                    .or_else(|| {
                        self.tab_entries
                            .iter()
                            .rev()
                            .map(|e| e.id)
                            .find(|&id| id != active_id)
                    });
                partner.map(|p| (p, active_id))
            }
        };

        let Some((left_id, right_id)) = candidate else {
            self.split_pair = None;
            self.last_split_visible = false;
            return (Some(active_id), None);
        };

        let left_kind = self
            .tab_entries
            .iter()
            .find(|e| e.id == left_id)
            .map(|e| e.kind);
        let right_kind = self
            .tab_entries
            .iter()
            .find(|e| e.id == right_id)
            .map(|e| e.kind);
        let (Some(lk), Some(rk)) = (left_kind, right_kind) else {
            self.last_split_visible = false;
            return (Some(active_id), None);
        };

        if can_show_split(lk, rk, inner_width, self.last_split_visible) {
            self.split_pair = Some((left_id, right_id));
            self.last_split_visible = true;
            (Some(left_id), Some(right_id))
        } else {
            self.last_split_visible = false;
            (Some(active_id), None)
        }
    }

    /// Explicitly pairs the focused tab with `partner_id`, leaving single view.
    pub fn split_with(&mut self, partner_id: u64) {
        let Some(active_id) = self.active_tab_id else {
            return;
        };
        if active_id == partner_id || !self.tab_entries.iter().any(|e| e.id == partner_id) {
            return;
        }
        let already_active_pair = self.last_split_visible
            && !self.single_view_preference
            && !self.suppress_auto_split_after_close
            && matches!(
                self.split_pair,
                Some((l, r))
                    if (l == active_id && r == partner_id) || (l == partner_id && r == active_id)
            );
        self.single_view_preference = false;
        self.suppress_auto_split_after_close = false;
        if !already_active_pair {
            self.split_pair = Some((active_id, partner_id));
        }
        self.last_distinct_tab_id = Some(partner_id);
        self.split_menu_open = false;
    }

    /// Persists the explicit Single View / Auto Split preference.
    pub fn set_single_view(&mut self, single: bool) {
        self.single_view_preference = single;
        if single {
            self.last_split_visible = false;
        } else {
            self.suppress_auto_split_after_close = false;
        }
        self.split_menu_open = false;
    }

    /// Builds the ordered `Split with…` menu rows for the focused tab at `inner_width`.
    /// Exactly one row has `active == true` whenever a tab is active.
    #[must_use]
    pub fn split_menu_items(&self, inner_width: f32) -> Vec<SplitMenuItem> {
        let Some(active) = self.active_entry() else {
            return Vec::new();
        };
        let (vis_left, vis_right) = self.current_visible_ids();
        let currently_split = vis_left.is_some() && vis_right.is_some();
        let active_partner_id = if currently_split {
            if vis_left == Some(active.id) {
                vis_right
            } else if vis_right == Some(active.id) {
                vis_left
            } else {
                None
            }
        } else {
            None
        };
        let mut items = Vec::with_capacity(self.tab_entries.len());
        items.push(SplitMenuItem {
            action: SplitMenuAction::SingleView,
            active: active_partner_id.is_none(),
            enabled: true,
            required_width: None,
        });
        for entry in self
            .tab_entries
            .iter()
            .copied()
            .filter(|e| e.id != active.id)
        {
            let is_active_partner = active_partner_id == Some(entry.id);
            let required = split_required_width(active.kind, entry.kind, currently_split);
            let enabled = is_active_partner
                || can_show_split(active.kind, entry.kind, inner_width, currently_split);
            items.push(SplitMenuItem {
                action: SplitMenuAction::SplitWith(entry.id),
                active: is_active_partner,
                enabled,
                required_width: (!enabled).then_some(required),
            });
        }
        items
    }

    /// Toggles the `Split with…` popover.
    pub fn toggle_split_menu(&mut self) {
        self.split_menu_open = !self.split_menu_open;
        if self.split_menu_open {
            self.tab_overflow_open = false;
            self.split_menu_selected = 0;
        }
    }

    /// Toggles the `Split with…` popover and highlights the currently active row when opening.
    pub fn toggle_split_menu_for_width(&mut self, inner_width: f32) {
        self.split_menu_open = !self.split_menu_open;
        if self.split_menu_open {
            self.tab_overflow_open = false;
            let items = self.split_menu_items(inner_width);
            self.split_menu_selected = items.iter().position(|i| i.active).unwrap_or(0);
        }
    }

    /// Closes the `Split with…` popover if open, returning whether state changed.
    pub fn close_split_menu(&mut self) -> bool {
        if self.split_menu_open {
            self.split_menu_open = false;
            true
        } else {
            false
        }
    }

    /// Moves the keyboard highlight in the `Split with…` popover across enabled rows.
    pub fn move_split_menu_selection(&mut self, delta: isize, inner_width: f32) {
        let items = self.split_menu_items(inner_width);
        if items.is_empty() {
            self.split_menu_selected = 0;
            return;
        }
        let len = items.len() as isize;
        let mut idx = self.split_menu_selected.min(items.len() - 1) as isize;
        let step = if delta < 0 { -1 } else { 1 };
        for _ in 0..items.len() {
            idx = (idx + step).rem_euclid(len);
            if items[idx as usize].enabled {
                self.split_menu_selected = idx as usize;
                return;
            }
        }
        self.split_menu_selected = 0;
    }

    /// Moves the keyboard highlight in the `Split with…` popover to the first enabled row.
    pub fn select_split_menu_first(&mut self, inner_width: f32) {
        let items = self.split_menu_items(inner_width);
        self.split_menu_selected = items.iter().position(|i| i.enabled).unwrap_or(0);
    }

    /// Moves the keyboard highlight in the `Split with…` popover to the last enabled row.
    pub fn select_split_menu_last(&mut self, inner_width: f32) {
        let items = self.split_menu_items(inner_width);
        self.split_menu_selected = items.iter().rposition(|i| i.enabled).unwrap_or(0);
    }

    /// Executes `action` if it is currently enabled at `inner_width`, closing the menu.
    pub fn activate_split_menu_action(
        &mut self,
        action: SplitMenuAction,
        inner_width: f32,
    ) -> bool {
        let items = self.split_menu_items(inner_width);
        let Some(item) = items.iter().find(|i| i.action == action) else {
            return false;
        };
        if !item.enabled {
            return false;
        }
        match action {
            SplitMenuAction::SingleView => self.set_single_view(true),
            SplitMenuAction::SplitWith(partner_id) => self.split_with(partner_id),
        }
        true
    }

    /// Executes the currently highlighted row in the `Split with…` popover if enabled.
    pub fn activate_split_menu_selection(&mut self, inner_width: f32) -> bool {
        let items = self.split_menu_items(inner_width);
        let Some(item) = items.get(self.split_menu_selected).copied() else {
            return false;
        };
        self.activate_split_menu_action(item.action, inner_width)
    }

    /// Returns the stored divider fraction for `(left_id, right_id)`, defaulting to `0.5`.
    #[must_use]
    pub fn pair_divider_fraction(&self, left_id: u64, right_id: u64) -> f32 {
        self.split_divider_fractions
            .get(&(left_id, right_id))
            .copied()
            .unwrap_or(0.5)
    }

    /// Sets and clamps the divider fraction for `(left_id, right_id)` to both sides' minima.
    pub fn set_pair_divider_fraction(
        &mut self,
        left_id: u64,
        right_id: u64,
        fraction: f32,
        inner_width: f32,
    ) {
        let Some(left_kind) = self
            .tab_entries
            .iter()
            .find(|e| e.id == left_id)
            .map(|e| e.kind)
        else {
            return;
        };
        let Some(right_kind) = self
            .tab_entries
            .iter()
            .find(|e| e.id == right_id)
            .map(|e| e.kind)
        else {
            return;
        };
        let avail = (inner_width - SPLIT_GUTTER_PX).max(1.0);
        let min_f = (tool_min_width(left_kind) / avail).clamp(0.1, 0.9);
        let max_f = (1.0 - tool_min_width(right_kind) / avail).clamp(min_f, 0.9);
        self.split_divider_fractions
            .insert((left_id, right_id), fraction.clamp(min_f, max_f));
    }

    /// Returns the currently visible tab IDs based on the last computed split state.
    #[must_use]
    pub fn current_visible_ids(&self) -> (Option<u64>, Option<u64>) {
        if self.launcher_open || self.tab_entries.is_empty() {
            return (None, None);
        }
        if self.last_split_visible
            && let Some((l, r)) = self.split_pair
        {
            return (Some(l), Some(r));
        }
        (self.active_tab_id, None)
    }

    /// Returns `true` when `tab_id` is currently visible (in single or split view).
    #[must_use]
    pub fn is_tab_id_visible(&self, tab_id: u64) -> bool {
        let (l, r) = self.current_visible_ids();
        l == Some(tab_id) || r == Some(tab_id)
    }

    /// Returns the currently active tab entry, if any (even if launcher is open).
    #[must_use]
    pub fn active_entry(&self) -> Option<RightPaneTabEntry> {
        let id = self.active_tab_id?;
        self.tab_entries.iter().find(|e| e.id == id).copied()
    }

    /// Returns the number of currently open tabs of kind `tab`.
    #[must_use]
    pub fn count_tabs_of_kind(&self, tab: RightPaneTab) -> usize {
        self.tab_entries.iter().filter(|e| e.kind == tab).count()
    }

    /// Returns the daemon/screen terminal key for a specific tab entry.
    /// Instance 1 uses the raw `session_id` for full compatibility with daemon/TUI;
    /// extra terminal tabs get isolated `"{session_id}--term-{id}"` PTY keys.
    #[must_use]
    pub fn terminal_key_for_entry(session_id: &str, entry: RightPaneTabEntry) -> String {
        if entry.instance <= 1 {
            session_id.to_string()
        } else {
            format!("{session_id}--term-{}", entry.id)
        }
    }

    /// Returns the terminal key for the currently active terminal tab (or `session_id`
    /// when no secondary terminal tab is active).
    #[must_use]
    pub fn active_terminal_key(&self, session_id: &str) -> String {
        if let Some(entry) = self.active_entry()
            && entry.kind == RightPaneTab::Terminal
        {
            return Self::terminal_key_for_entry(session_id, entry);
        }
        session_id.to_string()
    }

    /// Returns the display label for `entry`, keeping stable ordinal numbers
    /// (e.g. `"Side Chat 2"`) and disambiguating duplicate open filenames.
    #[must_use]
    pub fn tab_display_label(&self, entry: RightPaneTabEntry) -> String {
        if let Some(tab) = self.pull_tabs.get(&entry.id) {
            return format!("#{}", tab.key.number);
        }
        if entry.kind == RightPaneTab::Files
            && let Some(path) = self.open_file_path_for_tab(entry)
        {
            let all_paths: Vec<&str> = self
                .tab_entries
                .iter()
                .filter(|e| e.kind == RightPaneTab::Files)
                .filter_map(|e| self.open_file_path_for_tab(*e))
                .collect();
            return sanitize_single_line(&shortest_unique_filename(path, &all_paths));
        }
        let base = right_pane_tab_base_label(entry.kind);
        if entry.instance > 1 {
            format!("{base} {}", entry.instance)
        } else {
            base.to_string()
        }
    }

    /// Returns the full tooltip name for `entry`.
    #[must_use]
    pub fn tab_full_tooltip(&self, entry: RightPaneTabEntry) -> String {
        if let Some(tab) = self.pull_tabs.get(&entry.id) {
            return tab.key.canonical_url();
        }
        if entry.kind == RightPaneTab::Files
            && let Some(path) = self.open_file_path_for_tab(entry)
        {
            return sanitize_single_line(path);
        }
        self.tab_display_label(entry)
    }

    /// Short tab label and full title for `entry`. A terminal is named after the title its
    /// shell set, e.g. `pwsh` for `C:\\Program Files\\PowerShell\\7\\pwsh.exe`.
    #[must_use]
    pub fn tab_titles(
        &self,
        session_id: Option<&str>,
        entry: RightPaneTabEntry,
    ) -> (String, String) {
        let title = session_id
            .filter(|_| entry.kind == RightPaneTab::Terminal)
            .map(|id| Self::terminal_key_for_entry(id, entry))
            .and_then(|key| self.terminal_for_session(&key))
            .and_then(TerminalScreen::title);
        let Some(title) = title else {
            return (self.tab_display_label(entry), self.tab_full_tooltip(entry));
        };
        let full = sanitize_single_line(title);
        let tail = full
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        let name = tail.strip_suffix(".exe").unwrap_or(tail);
        let label = match (name.is_empty(), entry.instance) {
            (true, _) => self.tab_display_label(entry),
            (false, 0 | 1) => name.to_string(),
            (false, instance) => format!("{name} {instance}"),
        };
        (label, full)
    }

    /// Toggles the tab overflow popover, focusing the active tab row when opened.
    pub fn toggle_tab_overflow(&mut self) {
        self.tab_overflow_open = !self.tab_overflow_open;
        if self.tab_overflow_open {
            self.tab_overflow_selected = self
                .active_tab_id
                .and_then(|id| self.tab_entries.iter().position(|e| e.id == id))
                .unwrap_or(0);
        }
    }

    /// Closes the tab overflow popover if open, returning whether state changed.
    pub fn close_tab_overflow(&mut self) -> bool {
        if self.tab_overflow_open {
            self.tab_overflow_open = false;
            true
        } else {
            false
        }
    }

    /// Moves the highlight inside the tab overflow popover.
    pub fn move_tab_overflow_selection(&mut self, delta: isize) {
        if self.tab_entries.is_empty() {
            self.tab_overflow_selected = 0;
            return;
        }
        let len = self.tab_entries.len() as isize;
        let next = (self.tab_overflow_selected as isize + delta).rem_euclid(len);
        self.tab_overflow_selected = next as usize;
    }

    /// Adjusts `tab_strip_offset_px` so the active tab fits inside `viewport_width`.
    pub fn reveal_active_tab(&mut self, viewport_width: f32, tab_widths: &[f32], gap: f32) {
        let Some(active_idx) = self
            .active_tab_id
            .and_then(|id| self.tab_entries.iter().position(|e| e.id == id))
        else {
            self.tab_strip_offset_px = 0.0;
            return;
        };
        let mut x = 0.0f32;
        let mut active_range = 0.0..0.0;
        for (i, w) in tab_widths.iter().copied().enumerate() {
            if i == active_idx {
                active_range = x..(x + w);
                break;
            }
            x += w + gap;
        }
        self.tab_strip_offset_px =
            tab_strip_offset(viewport_width, active_range, self.tab_strip_offset_px);
    }

    /// Returns the open file path (if any) for a specific `Files` tab entry.
    #[must_use]
    pub fn open_file_path_for_tab(&self, entry: RightPaneTabEntry) -> Option<&str> {
        if entry.kind != RightPaneTab::Files {
            return None;
        }
        self.files_map
            .get(&entry.id)
            .and_then(|f| f.open_path.as_deref())
    }

    /// Returns the daemon/screen terminal key for a specific tab ID.
    #[must_use]
    pub fn terminal_key_for_tab(&self, session_id: &str, tab_id: u64) -> Option<String> {
        let entry = self
            .tab_entries
            .iter()
            .copied()
            .find(|e| e.id == tab_id && e.kind == RightPaneTab::Terminal)?;
        Some(Self::terminal_key_for_entry(session_id, entry))
    }

    /// Resizes the terminal screen owned by `tab_id` and returns a `ResizeTerminal`
    /// command only when its `(rows, cols)` grid actually changes.
    pub fn resize_terminal_cell(
        &mut self,
        session_id: &str,
        tab_id: u64,
        rows: u16,
        cols: u16,
    ) -> Option<ClientCommand> {
        let term_key = self.terminal_key_for_tab(session_id, tab_id)?;
        let screen = self.terminals.get_mut(&term_key)?;
        if screen.size() == (rows, cols) {
            return None;
        }
        screen.resize(rows, cols);
        if screen.is_exited() {
            return None;
        }
        Some(ClientCommand::ResizeTerminal {
            session_id: term_key,
            cols,
            rows,
        })
    }

    /// Returns `true` when `tab` is currently visible in single or split view.
    #[must_use]
    pub fn is_showing_tab(&self, tab: RightPaneTab) -> bool {
        if self.launcher_open || self.tab_entries.is_empty() {
            return false;
        }
        let (l, r) = self.current_visible_ids();
        self.tab_entries
            .iter()
            .any(|e| e.kind == tab && (l == Some(e.id) || r == Some(e.id)))
    }

    /// Returns the currently visible tab, or `None` when the launcher is shown.
    #[must_use]
    pub fn visible_tab(&self) -> Option<RightPaneTab> {
        if self.launcher_open || self.tab_entries.is_empty() {
            None
        } else {
            Some(self.active_tab)
        }
    }

    /// Clears session-scoped panel views when switching sessions while keeping
    /// per-session [`TerminalScreen`] buffers intact.
    pub fn reset_session_views(&mut self) {
        for id in self.pull_tabs.keys().copied().collect::<Vec<_>>() {
            self.close_tab_id(id);
        }
        self.default_side_chat.reset_for_session();
        self.default_diffs.reset();
        self.default_files.reset();
        self.checkpoints.reset();
        for side in self.side_chats.values_mut() {
            side.reset_for_session();
        }
        for files in self.files_map.values_mut() {
            files.reset();
        }
        for diffs in self.diffs_map.values_mut() {
            diffs.reset();
        }
        self.reset_browser();
    }

    /// Forgets the page of the Browser tab, also what was typed into its URL bar. The
    /// chosen list stays.
    pub fn reset_browser(&mut self) {
        let sub_tab = self.browser.sub_tab;
        self.browser = BrowserView::default();
        self.browser.sub_tab = sub_tab;
    }

    /// Returns the terminal screen for `session_id`, if present.
    #[must_use]
    pub fn terminal_for_session(&self, session_id: &str) -> Option<&TerminalScreen> {
        self.terminals.get(session_id)
    }

    /// Returns a mutable reference to the terminal screen for `session_id`.
    #[must_use]
    pub fn terminal_for_session_mut(&mut self, session_id: &str) -> Option<&mut TerminalScreen> {
        self.terminals.get_mut(session_id)
    }

    /// Creates or resets `session_id`'s [`TerminalScreen`] with `scrollback_limit` so
    /// re-opening an already-running terminal starts clean before receiving its recent
    /// output tail.
    pub fn open_terminal_with_scrollback(
        &mut self,
        session_id: &str,
        rows: u16,
        cols: u16,
        scrollback_limit: usize,
    ) -> &mut TerminalScreen {
        let entry = self
            .terminals
            .entry(session_id.to_string())
            .or_insert_with(|| TerminalScreen::with_scrollback(rows, cols, scrollback_limit));
        *entry = TerminalScreen::with_scrollback(rows, cols, scrollback_limit);
        entry
    }

    /// Creates or resets `session_id`'s [`TerminalScreen`] using the configured scrollback limit.
    pub fn open_terminal(&mut self, session_id: &str, rows: u16, cols: u16) -> &mut TerminalScreen {
        let limit = self.terminal_scrollback_limit;
        self.open_terminal_with_scrollback(session_id, rows, cols, limit)
    }

    /// Applies an updated scrollback line limit to every open terminal screen live
    /// without restarting any shell.
    pub fn apply_terminal_scrollback_limit(&mut self, limit: usize) {
        let clamped = limit.max(1);
        self.terminal_scrollback_limit = clamped;
        for screen in self.terminals.values_mut() {
            screen.set_scrollback_limit(clamped);
        }
    }

    /// Forgets all terminals, which can have changed while there was no connection.
    pub fn forget_terminals(&mut self) {
        self.terminals.clear();
        self.terminal_positions.clear();
    }

    /// Shows up to `max_bytes` of the output that is still waiting. Returns `true` if some is
    /// left.
    pub fn process_queued_output(&mut self, max_bytes: usize) -> bool {
        let mut left = false;
        // Every terminal gets its share, so none waits for the output of another.
        for screen in self.terminals.values_mut() {
            left |= screen.process_queued(max_bytes);
        }
        left
    }

    /// Shows the recent output of a terminal that was started, opened again, or lost output.
    pub fn apply_terminal_started(
        &mut self,
        session_id: &str,
        terminal_id: u64,
        output_seq: u64,
        tail: &str,
    ) {
        let screen = self.restart_screen(session_id, terminal_id, output_seq);
        screen.queue_bytes(tail.as_bytes());
        screen.process_queued(TERMINAL_OUTPUT_AT_ONCE);
    }

    /// Feeds live `TerminalOutput` bytes into `session_id`'s terminal screen. Skips output
    /// that the screen already shows, and output of earlier terminals. Also skips terminals
    /// that were never opened here: opening one then loads its earlier output too.
    pub fn apply_terminal_output(
        &mut self,
        session_id: &str,
        terminal_id: u64,
        output_seq: u64,
        data: &str,
    ) {
        if !self.terminals.contains_key(session_id) {
            return;
        }
        match self.terminal_positions.get_mut(session_id) {
            Some(shown) if terminal_id < shown.terminal_id => return,
            Some(shown) if terminal_id == shown.terminal_id => {
                if output_seq <= shown.output_seq {
                    return;
                }
                shown.output_seq = output_seq;
            }
            // Another client started a terminal.
            _ => {
                self.restart_screen(session_id, terminal_id, output_seq);
            }
        }
        if let Some(screen) = self.terminals.get_mut(session_id) {
            screen.queue_bytes(data.as_bytes());
            screen.process_queued(TERMINAL_OUTPUT_AT_ONCE);
        }
    }

    /// Marks `session_id`'s terminal screen as exited with `exit_code`, unless it shows a
    /// newer terminal or none was opened here.
    pub fn apply_terminal_exit(
        &mut self,
        session_id: &str,
        terminal_id: u64,
        exit_code: Option<i32>,
    ) {
        if !self.terminals.contains_key(session_id) {
            return;
        }
        let shown = self.terminal_positions.get(session_id);
        if shown.is_some_and(|shown| terminal_id < shown.terminal_id) {
            return;
        }
        if shown.is_none_or(|shown| terminal_id > shown.terminal_id) {
            self.restart_screen(session_id, terminal_id, 0);
        }
        if let Some(screen) = self.terminals.get_mut(session_id) {
            screen.set_exited(exit_code);
        }
    }

    /// Empties the screen of `session_id` for the output of `terminal_id`, keeping its size.
    fn restart_screen(
        &mut self,
        session_id: &str,
        terminal_id: u64,
        output_seq: u64,
    ) -> &mut TerminalScreen {
        self.terminal_positions.insert(
            session_id.to_string(),
            TerminalPosition {
                terminal_id,
                output_seq,
            },
        );
        let (rows, cols) = self.terminals.get(session_id).map_or(
            (DEFAULT_TERMINAL_ROWS, DEFAULT_TERMINAL_COLS),
            TerminalScreen::size,
        );
        self.open_terminal(session_id, rows, cols)
    }
}

/// Single constructor for `ClientCommand::RunTerminalInput` so a future
/// `SecretText` wrapper (`From<String>`) only needs to be handled here.
#[allow(clippy::useless_conversion)]
#[must_use]
pub fn build_terminal_input_command(session_id: String, data: String) -> ClientCommand {
    ClientCommand::RunTerminalInput {
        session_id,
        data: data.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeal_protocol::{AutonomyMode, BackendKind};

    #[test]
    fn relative_time_formats_minutes_hours_and_days() {
        let now = 1_700_100_000;
        assert_eq!(format_relative_time(now, now), "now");
        assert_eq!(format_relative_time(now - 45, now), "now");
        assert_eq!(format_relative_time(now - 300, now), "5m");
        assert_eq!(format_relative_time(now - 3600, now), "1h");
        assert_eq!(format_relative_time(now - 5 * 3600, now), "5h");
        assert_eq!(format_relative_time(now - 86_400, now), "1d");
        assert_eq!(format_relative_time(now - 4 * 86_400, now), "4d");
    }

    #[test]
    fn pinned_and_unpinned_sessions_partition_and_sort_newest_first() {
        let mk = |id: &str, pinned: bool, archived: bool, ts: i64| SessionSummary {
            account: None,
            session_id: id.to_string(),
            title: format!("Thread {id}"),
            workspace_root: "C:\\repo".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            pinned,
            archived,
            last_message_at: ts,
            created_at: 10,
            activity: zeal_protocol::SessionActivity::default(),
        };
        let mut fallback_tie = mk("arch-b", false, true, 0);
        fallback_tie.created_at = 250;
        let sessions = [
            mk("old-unpinned", false, false, 100),
            mk("pin-old", true, false, 200),
            mk("arch-oldest", false, true, 150),
            mk("arch-a", false, true, 250),
            mk("arch-c", false, true, 250),
            fallback_tie,
            mk("arch-newest", false, true, 300),
            mk("new-unpinned", false, false, 400),
            mk("pin-new", true, false, 500),
        ];
        let pane = LeftPaneState::default();
        let pinned_ids: Vec<&str> = pane
            .pinned_sessions(&sessions)
            .into_iter()
            .map(|s| s.session_id.as_str())
            .collect();
        assert_eq!(pinned_ids, ["pin-new", "pin-old"]);

        let unpinned = pane.unpinned_sessions_by_workspace(&sessions);
        assert_eq!(unpinned.len(), 1);
        let unpinned_ids: Vec<&str> = unpinned[0]
            .1
            .iter()
            .map(|s| s.session_id.as_str())
            .collect();
        assert_eq!(unpinned_ids, ["new-unpinned", "old-unpinned"]);

        let archived_newest: Vec<&str> = pane
            .archived_sessions(&sessions)
            .into_iter()
            .map(|s| s.session_id.as_str())
            .collect();
        assert_eq!(
            archived_newest,
            ["arch-newest", "arch-a", "arch-c", "arch-b", "arch-oldest"]
        );

        let archived_oldest_first: Vec<&str> = pane
            .archived_sessions_oldest_first(&sessions)
            .into_iter()
            .map(|s| s.session_id.as_str())
            .collect();
        assert_eq!(
            archived_oldest_first,
            ["arch-oldest", "arch-a", "arch-b", "arch-c", "arch-newest"]
        );

        // Zero and one archived session cases plus filter matching.
        assert!(pane.archived_sessions_oldest_first(&[]).is_empty());
        let mut filtered = LeftPaneState {
            thread_filter: "arch-c".to_string(),
            ..Default::default()
        };
        assert_eq!(
            filtered
                .archived_sessions_oldest_first(&sessions)
                .into_iter()
                .map(|s| s.session_id.as_str())
                .collect::<Vec<_>>(),
            ["arch-c"]
        );
        filtered.thread_filter = "no-match".to_string();
        assert!(
            filtered
                .archived_sessions_oldest_first(&sessions)
                .is_empty()
        );
    }

    #[test]
    fn archived_drawer_height_and_project_menu_helpers() {
        // Archived drawer height: zero, one, many capped, and short-window reserve.
        assert_eq!(archived_list_height(0, 26.0, 500.0), 0.0);
        assert_eq!(archived_list_height(1, 26.0, 500.0), 28.0);
        assert_eq!(archived_list_height(3, 26.0, 500.0), 84.0);
        assert_eq!(
            archived_list_height(20, 26.0, 600.0),
            MAX_ARCHIVED_LIST_HEIGHT_PX
        );
        let short_h = archived_list_height(20, 26.0, 260.0);
        assert_eq!(short_h, 117.0);
        assert!(260.0 - short_h >= MIN_PROJECTS_HEIGHT_PX);
        assert_eq!(archived_list_height(20, 26.0, 60.0), 26.0);

        // Project menu open closes thread menu, retargets second project, and closes cleanly.
        let mut pane = LeftPaneState {
            thread_menu_session_id: Some("s1".to_string()),
            thread_menu_anchor: Some((10, 20)),
            ..Default::default()
        };
        pane.open_project_menu("C:\\alpha".to_string(), (100, 120));
        assert!(pane.thread_menu_session_id.is_none());
        assert_eq!(pane.project_menu_workspace.as_deref(), Some("C:\\alpha"));
        assert_eq!(pane.project_menu_anchor, Some((100, 120)));

        pane.open_project_menu("C:\\beta".to_string(), (140, 260));
        assert_eq!(pane.project_menu_workspace.as_deref(), Some("C:\\beta"));
        assert_eq!(pane.project_menu_anchor, Some((140, 260)));

        pane.close_project_menu();
        assert!(pane.project_menu_workspace.is_none());
        assert!(pane.project_menu_anchor.is_none());

        // Project menu positioning clamps within all four window edges including bottom.
        assert_eq!(
            project_menu_position((180, 120), 1280.0, 800.0),
            (188.0, 112.0)
        );
        assert_eq!(
            project_menu_position((1250, 120), 1280.0, 800.0),
            (1280.0 - PROJECT_MENU_WIDTH_PX - 12.0, 112.0)
        );
        assert_eq!(
            project_menu_position((180, 490), 1280.0, 500.0),
            (188.0, 500.0 - PROJECT_MENU_HEIGHT_PX - 12.0)
        );
        assert_eq!(project_menu_position((-10, 10), 1280.0, 500.0), (8.0, 48.0));
        assert_eq!(
            project_menu_position((180, 180), 300.0, 200.0),
            (102.0, 200.0 - PROJECT_MENU_HEIGHT_PX - 12.0)
        );

        // Hit-testing headers through backdrop respects full header row and scroll clip.
        let headers = vec![
            ("C:\\alpha".to_string(), 8.0, 100.0, 220.0, 32.0),
            ("C:\\beta".to_string(), 8.0, 180.0, 220.0, 32.0),
            ("C:\\scrolled".to_string(), 8.0, 380.0, 220.0, 32.0),
        ];
        let clip = Some((0.0, 90.0, 240.0, 200.0));
        // Folder icon, name, and empty trailing space all resolve to C:\beta.
        assert_eq!(
            hit_test_project_header(&headers, clip, 24.0, 196.0),
            Some("C:\\beta")
        );
        assert_eq!(
            hit_test_project_header(&headers, clip, 90.0, 196.0),
            Some("C:\\beta")
        );
        assert_eq!(
            hit_test_project_header(&headers, clip, 210.0, 196.0),
            Some("C:\\beta")
        );
        // Header below scroll viewport clip is ignored.
        assert_eq!(hit_test_project_header(&headers, clip, 90.0, 396.0), None);
        // Blank space between headers misses.
        assert_eq!(hit_test_project_header(&headers, clip, 90.0, 150.0), None);
    }

    #[test]
    fn right_pane_launcher_and_dynamic_tabs_lifecycle() {
        let mut right = RightPaneState::default();
        assert!(right.launcher_open);
        assert!(right.open_tabs.is_empty());
        assert_eq!(right.visible_tab(), None);

        right.open_tab(RightPaneTab::Files);
        assert!(!right.launcher_open);
        assert_eq!(right.open_tabs, vec![RightPaneTab::Files]);
        assert_eq!(right.visible_tab(), Some(RightPaneTab::Files));
        assert!(right.is_showing_tab(RightPaneTab::Files));

        // Opening an already-open tab focuses it without duplicating.
        right.open_tab(RightPaneTab::Terminal);
        right.open_tab(RightPaneTab::Files);
        assert_eq!(
            right.open_tabs,
            vec![RightPaneTab::Files, RightPaneTab::Terminal]
        );
        assert_eq!(right.visible_tab(), Some(RightPaneTab::Files));

        // Showing launcher keeps open tabs intact.
        right.show_launcher();
        assert!(right.launcher_open);
        assert_eq!(right.visible_tab(), None);
        assert!(!right.is_showing_tab(RightPaneTab::Files));
        assert_eq!(right.open_tabs.len(), 2);

        // Returning to Terminal then closing it falls back to Files.
        right.open_tab(RightPaneTab::Terminal);
        right.close_tab(RightPaneTab::Terminal);
        assert_eq!(right.open_tabs, vec![RightPaneTab::Files]);
        assert_eq!(right.visible_tab(), Some(RightPaneTab::Files));

        // Closing the final tab returns cleanly to the launcher.
        right.close_tab(RightPaneTab::Files);
        assert!(right.open_tabs.is_empty());
        assert!(right.launcher_open);
        assert_eq!(right.visible_tab(), None);
    }

    #[test]
    fn right_pane_supports_multiple_terminal_side_chat_files_and_review_tabs() {
        let mut right = RightPaneState::default();

        // Open two Terminal tabs -> distinct PTY keys.
        let t1 = right.open_new_tab(RightPaneTab::Terminal);
        assert_eq!(right.active_terminal_key("sess-1"), "sess-1");
        let t2 = right.open_new_tab(RightPaneTab::Terminal);
        assert_ne!(t1, t2);
        assert_eq!(right.count_tabs_of_kind(RightPaneTab::Terminal), 2);
        assert_eq!(
            right.active_terminal_key("sess-1"),
            format!("sess-1--term-{t2}")
        );

        // Open two Files tabs -> independent open_path preserved across switches.
        let f1 = right.open_new_tab(RightPaneTab::Files);
        right.files_mut(f1).unwrap().open_path = Some("src/main.rs".to_string());
        let f2 = right.open_new_tab(RightPaneTab::Files);
        assert_eq!(right.files(f2).unwrap().open_path, None);
        right.files_mut(f2).unwrap().open_path = Some("src/theme.rs".to_string());

        right.activate_tab_id(f1);
        assert_eq!(
            right.active_files().open_path.as_deref(),
            Some("src/main.rs")
        );
        right.activate_tab_id(f2);
        assert_eq!(
            right.active_files().open_path.as_deref(),
            Some("src/theme.rs")
        );

        // History (Checkpoints) remains singleton.
        let h1 = right.open_new_tab(RightPaneTab::Checkpoints);
        let h2 = right.open_new_tab(RightPaneTab::Checkpoints);
        assert_eq!(h1, h2);
        assert_eq!(right.count_tabs_of_kind(RightPaneTab::Checkpoints), 1);

        // Closing t2 leaves t1 intact.
        let removed = right.close_tab_id(t2);
        assert_eq!(removed.map(|e| e.id), Some(t2));
        assert_eq!(right.count_tabs_of_kind(RightPaneTab::Terminal), 1);
    }

    #[test]
    fn file_explorer_tree_sorts_dirs_first_and_expands_nested_folders() {
        let mut files = FileViewerState::default();
        assert!(files.explorer_open);

        files.expect_dir(None);
        files.apply_file_list(
            None,
            vec![
                WorkspaceFileEntry {
                    path: "README.md".to_string(),
                    is_dir: false,
                    size_bytes: Some(100),
                },
                WorkspaceFileEntry {
                    path: "src".to_string(),
                    is_dir: true,
                    size_bytes: None,
                },
                WorkspaceFileEntry {
                    path: "Cargo.toml".to_string(),
                    is_dir: false,
                    size_bytes: Some(200),
                },
            ],
        );

        let root_rows = files.flattened_tree();
        assert_eq!(
            root_rows
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec!["src", "Cargo.toml", "README.md"]
        );

        // Expanding `src` requests its children once and flattens them at depth 1.
        assert!(files.toggle_dir("src"));
        files.apply_file_list(
            Some("src".to_string()),
            vec![WorkspaceFileEntry {
                path: "src/main.rs".to_string(),
                is_dir: false,
                size_bytes: Some(50),
            }],
        );

        let expanded_rows = files.flattened_tree();
        assert_eq!(expanded_rows.len(), 4);
        assert_eq!(expanded_rows[0].name, "src");
        assert!(expanded_rows[0].expanded);
        assert_eq!(expanded_rows[1].name, "main.rs");
        assert_eq!(expanded_rows[1].depth, 1);

        // Collapsing all returns to the 3 root entries.
        files.collapse_all_dirs();
        assert_eq!(files.flattened_tree().len(), 3);
    }

    #[test]
    fn tool_chooser_order_state_and_shortcuts() {
        assert_eq!(
            RIGHT_PANE_TOOL_ORDER,
            [
                RightPaneTab::Diffs,
                RightPaneTab::Files,
                RightPaneTab::Terminal,
                RightPaneTab::Browser,
                RightPaneTab::SideChat,
                RightPaneTab::Checkpoints,
            ]
        );

        let mut chooser = ToolChooserState::default();
        assert!(!chooser.open);
        assert_eq!(chooser.anchor, None);
        assert!(!chooser.close());

        chooser.open(ToolChooserAnchor::TitlebarButton);
        assert!(chooser.open);
        assert_eq!(chooser.anchor, Some(ToolChooserAnchor::TitlebarButton));
        assert_eq!(chooser.selected_index, 0);
        assert_eq!(chooser.selected_tab(), RightPaneTab::Diffs);

        // Wrap backward from 0 -> last.
        chooser.move_selection(-1);
        assert_eq!(chooser.selected_index, 5);
        assert_eq!(chooser.selected_tab(), RightPaneTab::Checkpoints);

        // Wrap forward from last -> 0.
        chooser.move_selection(1);
        assert_eq!(chooser.selected_index, 0);
        assert_eq!(chooser.selected_tab(), RightPaneTab::Diffs);

        chooser.select_last();
        assert_eq!(chooser.selected_tab(), RightPaneTab::Checkpoints);
        chooser.select_first();
        assert_eq!(chooser.selected_tab(), RightPaneTab::Diffs);

        // Re-opening resets selection and updates anchor.
        chooser.move_selection(2);
        chooser.open(ToolChooserAnchor::RightPanePlusButton);
        assert_eq!(chooser.anchor, Some(ToolChooserAnchor::RightPanePlusButton));
        assert_eq!(chooser.selected_index, 0);

        // Closing is idempotent.
        assert!(chooser.close());
        assert!(!chooser.open);
        assert_eq!(chooser.anchor, None);
        assert_eq!(chooser.selected_index, 0);
        assert!(!chooser.close());

        assert_eq!(
            ToolChooserState::tab_for_shortcut_digit("1"),
            Some(RightPaneTab::Diffs)
        );
        assert_eq!(
            ToolChooserState::tab_for_shortcut_digit("2"),
            Some(RightPaneTab::Files)
        );
        assert_eq!(
            ToolChooserState::tab_for_shortcut_digit("3"),
            Some(RightPaneTab::Terminal)
        );
        assert_eq!(
            ToolChooserState::tab_for_shortcut_digit("4"),
            Some(RightPaneTab::Browser)
        );
        assert_eq!(
            ToolChooserState::tab_for_shortcut_digit("5"),
            Some(RightPaneTab::SideChat)
        );
        assert_eq!(
            ToolChooserState::tab_for_shortcut_digit("6"),
            Some(RightPaneTab::Checkpoints)
        );
        assert_eq!(ToolChooserState::tab_for_shortcut_digit("0"), None);
        assert_eq!(ToolChooserState::tab_for_shortcut_digit("7"), None);
        assert_eq!(ToolChooserState::tab_for_shortcut_digit("a"), None);
    }

    #[test]
    fn right_pane_has_restorable_content_and_tool_chooser_closes_menus() {
        let mut right = RightPaneState::default();
        assert!(!right.has_restorable_content());

        right.split_menu_open = true;
        right.tab_overflow_open = true;
        right.open_tool_chooser(ToolChooserAnchor::TitlebarButton);
        assert!(right.tool_chooser.open);
        assert!(!right.split_menu_open);
        assert!(!right.tab_overflow_open);

        right.open_tab(RightPaneTab::Files);
        assert!(right.has_restorable_content());
        assert!(!right.tool_chooser.open);

        right.open_tool_chooser(ToolChooserAnchor::RightPanePlusButton);
        let term_id = right.open_new_tab(RightPaneTab::Terminal);
        assert!(!right.tool_chooser.open);

        right.open_tool_chooser(ToolChooserAnchor::RightPanePlusButton);
        right.activate_tab_id(term_id);
        assert!(!right.tool_chooser.open);

        right.open_tool_chooser(ToolChooserAnchor::TitlebarButton);
        assert!(right.close_tool_chooser());
        assert!(!right.close_tool_chooser());

        right.close_tab(RightPaneTab::Terminal);
        assert!(right.has_restorable_content());
        right.close_tab(RightPaneTab::Files);
        assert!(!right.has_restorable_content());
    }

    #[test]
    fn compute_tool_chooser_layout_anchors_and_clamps() {
        // Anchored wide window: right-aligned beneath trigger.
        let anchored = compute_tool_chooser_layout(
            Some((900.0, 10.0, 960.0, 36.0)),
            1280.0,
            800.0,
            40.0,
            true,
            false,
        );
        assert_eq!(anchored.width, TOOL_CHOOSER_WIDTH_PX);
        assert_eq!(anchored.left, 960.0 - TOOL_CHOOSER_WIDTH_PX);
        assert_eq!(anchored.top, 42.0);

        // Narrow viewport clamps width and keeps left within margins.
        let narrow = compute_tool_chooser_layout(
            Some((10.0, 10.0, 40.0, 36.0)),
            190.0,
            800.0,
            40.0,
            true,
            false,
        );
        assert_eq!(narrow.width, 174.0);
        assert_eq!(narrow.left, TOOL_CHOOSER_MARGIN_PX);

        // Very narrow viewport respects 160px minimum width floor and left margin.
        let tiny = compute_tool_chooser_layout(None, 120.0, 800.0, 40.0, true, false);
        assert_eq!(tiny.width, 160.0);
        assert_eq!(tiny.left, TOOL_CHOOSER_MARGIN_PX);

        // Short viewport clamps bottom within margins; compact height is 12px shorter.
        let normal_h = 12.0 + 6.0 * 30.0 + 5.0 * 2.0; // 202.0
        let compact_h = 12.0 + 6.0 * 28.0 + 5.0 * 2.0; // 190.0
        let short_normal = compute_tool_chooser_layout(
            Some((800.0, 180.0, 840.0, 210.0)),
            1280.0,
            240.0,
            40.0,
            true,
            false,
        );
        assert_eq!(short_normal.top, 240.0 - normal_h - TOOL_CHOOSER_MARGIN_PX);
        let short_compact = compute_tool_chooser_layout(
            Some((800.0, 180.0, 840.0, 210.0)),
            1280.0,
            240.0,
            40.0,
            true,
            true,
        );
        assert_eq!(
            short_compact.top,
            240.0 - compact_h - TOOL_CHOOSER_MARGIN_PX
        );
        assert_eq!(short_compact.top - short_normal.top, 12.0);

        // Fallback insets differ for Windows (window controls) vs macOS.
        let win_fb = compute_tool_chooser_layout(None, 1280.0, 800.0, 38.0, true, false);
        assert_eq!(win_fb.left, 1280.0 - 114.0 - TOOL_CHOOSER_WIDTH_PX);
        assert_eq!(win_fb.top, 44.0);
        let mac_fb = compute_tool_chooser_layout(None, 1280.0, 800.0, 38.0, false, false);
        assert_eq!(mac_fb.left, 1280.0 - 12.0 - TOOL_CHOOSER_WIDTH_PX);
        assert_eq!(mac_fb.top, 44.0);
    }
}
