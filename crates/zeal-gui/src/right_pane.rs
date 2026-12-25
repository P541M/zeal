//! Pure headless-testable state models for the Left and Right Mission Control panes.

use crate::terminal_model::TerminalScreen;
use std::collections::{HashMap, HashSet};
use zeal_protocol::{
    CheckpointSummary, ClientCommand, CrossReviewSummary, DiffHunk, DiffLineKind, FileDiff,
    ProviderHealthEntry, ReviewFinding, SessionSummary, SubagentSummary, TaskSummary,
    WorkspaceFileEntry,
};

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
    Terminal,
}

/// One question/answer exchange inside the Side Chat tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideChatEntry {
    pub question_seq: u64,
    pub question: String,
    pub answer: Option<Result<String, String>>,
    pub promoted: bool,
}

/// Pure state for the Side Chat tab (mirrors `zeal-tui`'s `SideChatView`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SideChatPanelState {
    pub entries: Vec<SideChatEntry>,
}

impl SideChatPanelState {
    /// Clears all side chat entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Records a side chat question; clears prior entries when `fresh` is true.
    pub fn push_question(&mut self, seq: u64, content: String, fresh: bool) {
        if fresh {
            self.entries.clear();
        }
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

    /// Returns `true` while the latest side chat question is awaiting an answer.
    #[must_use]
    pub fn is_streaming(&self) -> bool {
        self.entries.last().is_some_and(|e| e.answer.is_none())
    }

    /// Builds a `SendSideChatMessage` command.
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
        }
    }

    /// Builds a `CancelSideChat` command.
    #[must_use]
    pub fn build_cancel_command(&self, session_id: &str) -> ClientCommand {
        ClientCommand::CancelSideChat {
            session_id: session_id.to_string(),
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

/// Pure state for the Diffs & Worktrees tab with inline cross-review findings.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DiffPanelState {
    pub worktree_id: Option<String>,
    pub requested_worktree_id: Option<String>,
    pub files: Vec<FileDiff>,
    pub accepted_hunks: HashSet<String>,
    pub review: Option<CrossReviewSummary>,
    pub last_merge_report: Option<String>,
}

impl DiffPanelState {
    /// Clears all diff and review state (used on session switch).
    pub fn reset(&mut self) {
        self.worktree_id = None;
        self.requested_worktree_id = None;
        self.files.clear();
        self.accepted_hunks.clear();
        self.review = None;
        self.last_merge_report = None;
    }

    /// Records the worktree the user is requesting a diff for so late responses
    /// for a previously viewed worktree are ignored.
    pub fn expect_worktree(&mut self, worktree_id: Option<String>) {
        if self.worktree_id != worktree_id {
            self.worktree_id = None;
            self.files.clear();
            self.accepted_hunks.clear();
            self.review = None;
        }
        self.requested_worktree_id = worktree_id;
    }

    /// Whether a diff of `worktree_id` was requested or is shown.
    #[must_use]
    pub fn awaits(&self, worktree_id: &str) -> bool {
        self.requested_worktree_id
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
        self.accepted_hunks = files
            .iter()
            .flat_map(|f| f.hunks.iter().map(|h| h.id.clone()))
            .filter(|id| !is_refresh || self.accepted_hunks.contains(id))
            .collect();
        self.worktree_id = Some(worktree_id);
        self.files = files;
    }

    /// Stores a cross-agent review result when it matches the active or
    /// expected worktree.
    pub fn apply_review(&mut self, review: CrossReviewSummary) {
        let matches_active = self.worktree_id.as_deref() == Some(review.worktree_id.as_str());
        let matches_expected = self.worktree_id.is_none()
            && self.requested_worktree_id.as_deref() == Some(review.worktree_id.as_str());
        if matches_active || matches_expected {
            self.review = Some(review);
        }
    }

    /// Records a completed hunk merge report for the active worktree.
    pub fn record_merged(
        &mut self,
        worktree_id: &str,
        applied_files: &[String],
        applied_hunks: usize,
    ) {
        if self.worktree_id.as_deref() == Some(worktree_id) {
            self.last_merge_report = Some(format!(
                "Merged {applied_hunks} hunk(s) across {} file(s)",
                applied_files.len()
            ));
        }
    }

    /// Toggles accept/reject for `hunk_id` if it belongs to the current diff.
    pub fn toggle_hunk(&mut self, hunk_id: &str) {
        if !self.has_hunk(hunk_id) {
            return;
        }
        if !self.accepted_hunks.remove(hunk_id) {
            self.accepted_hunks.insert(hunk_id.to_string());
        }
    }

    /// Explicitly sets whether `hunk_id` is accepted.
    pub fn set_hunk_accepted(&mut self, hunk_id: &str, accepted: bool) {
        if !self.has_hunk(hunk_id) {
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
    /// `None` if no worktree is active or no hunks are accepted.
    #[must_use]
    pub fn build_apply_command(&self) -> Option<ClientCommand> {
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

/// Pure state for the Files viewer tab with line-range `@` mention formatting.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileViewerState {
    pub current_dir: Option<String>,
    pub requested_dir: Option<Option<String>>,
    pub entries: Vec<WorkspaceFileEntry>,
    pub open_path: Option<String>,
    pub requested_file: Option<String>,
    pub start_line: usize,
    pub total_lines: usize,
    pub truncated: bool,
    pub content: String,
    pub selected_lines: Option<(usize, usize)>,
}

impl FileViewerState {
    /// Clears all directory, open file, and selection state.
    pub fn reset(&mut self) {
        self.current_dir = None;
        self.requested_dir = None;
        self.entries.clear();
        self.open_path = None;
        self.requested_file = None;
        self.start_line = 0;
        self.total_lines = 0;
        self.truncated = false;
        self.content.clear();
        self.selected_lines = None;
    }

    /// Records the directory currently requested so late responses for earlier
    /// directories are ignored.
    pub fn expect_dir(&mut self, path: Option<String>) {
        self.requested_dir = Some(path);
    }

    /// Records the file currently requested so late responses for earlier files
    /// are ignored.
    pub fn expect_file(&mut self, path: String) {
        self.requested_file = Some(path);
        self.selected_lines = None;
    }

    /// Applies a `WorkspaceFileList` response unless it is stale.
    pub fn apply_file_list(&mut self, path: Option<String>, entries: Vec<WorkspaceFileEntry>) {
        if let Some(ref expected) = self.requested_dir
            && expected != &path
        {
            return;
        }
        self.current_dir = path;
        self.entries = entries;
        self.requested_dir = None;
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
        self.selected_lines = None;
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
}

/// Pure state for the Checkpoints rewind timeline tab.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CheckpointsPanelState {
    pub checkpoints: Vec<CheckpointSummary>,
    pub last_restore_report: Option<String>,
}

impl CheckpointsPanelState {
    /// Clears checkpoints and restore report (used on session switch).
    pub fn reset(&mut self) {
        self.checkpoints.clear();
        self.last_restore_report = None;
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

/// Pure state for the collapsible Left Pane (workspaces, tasks, subagents, provider health).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LeftPaneState {
    pub tasks: Vec<TaskSummary>,
    pub subagents: Vec<SubagentSummary>,
    pub providers: Vec<ProviderHealthEntry>,
}

impl LeftPaneState {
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

    /// Groups `sessions` by workspace root in deterministic first-seen order.
    #[must_use]
    pub fn sessions_by_workspace<'a>(
        &self,
        sessions: &'a [SessionSummary],
    ) -> Vec<(String, Vec<&'a SessionSummary>)> {
        let mut groups: Vec<(String, Vec<&'a SessionSummary>)> = Vec::new();
        let mut index_by_key: HashMap<String, usize> = HashMap::new();
        for session in sessions {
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

    /// Builds a `CancelTask` command for `task_id`.
    #[must_use]
    pub fn build_cancel_task_command(task_id: &str) -> ClientCommand {
        ClientCommand::CancelTask {
            task_id: task_id.to_string(),
        }
    }
}

fn normalize_workspace_key(path: &str) -> String {
    let norm = path.replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(windows) {
        norm.to_ascii_lowercase()
    } else {
        norm
    }
}

/// Aggregate state for the tabbed Right Pane, including per-session terminals.
#[derive(Debug, Default)]
pub struct RightPaneState {
    pub active_tab: RightPaneTab,
    pub side_chat: SideChatPanelState,
    pub diffs: DiffPanelState,
    pub files: FileViewerState,
    pub checkpoints: CheckpointsPanelState,
    pub terminals: HashMap<String, TerminalScreen>,
    /// Which output each terminal screen shows.
    terminal_positions: HashMap<String, TerminalPosition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TerminalPosition {
    terminal_id: u64,
    output_seq: u64,
}

impl RightPaneState {
    /// Clears session-scoped panel views when switching sessions while keeping
    /// per-session [`TerminalScreen`] buffers intact.
    pub fn reset_session_views(&mut self) {
        self.side_chat.clear();
        self.diffs.reset();
        self.files.reset();
        self.checkpoints.reset();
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

    /// Creates or resets `session_id`'s [`TerminalScreen`] so re-opening an
    /// already-running terminal starts clean before receiving its recent output
    /// tail.
    pub fn open_terminal(&mut self, session_id: &str, rows: u16, cols: u16) -> &mut TerminalScreen {
        let entry = self
            .terminals
            .entry(session_id.to_string())
            .or_insert_with(|| TerminalScreen::new(rows, cols));
        *entry = TerminalScreen::new(rows, cols);
        entry
    }

    /// Shows the recent output of a terminal that was started, opened again, or lost output.
    pub fn apply_terminal_started(
        &mut self,
        session_id: &str,
        terminal_id: u64,
        output_seq: u64,
        tail: &str,
    ) {
        self.restart_screen(session_id, terminal_id, output_seq)
            .process_bytes(tail.as_bytes());
    }

    /// Feeds live `TerminalOutput` bytes into `session_id`'s terminal screen. Skips output
    /// that the screen already shows, and output of earlier terminals.
    pub fn apply_terminal_output(
        &mut self,
        session_id: &str,
        terminal_id: u64,
        output_seq: u64,
        data: &str,
    ) {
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
        self.terminals
            .entry(session_id.to_string())
            .or_insert_with(|| TerminalScreen::new(DEFAULT_TERMINAL_ROWS, DEFAULT_TERMINAL_COLS))
            .process_bytes(data.as_bytes());
    }

    /// Marks `session_id`'s terminal screen as exited with `exit_code`, unless it shows a
    /// newer terminal.
    pub fn apply_terminal_exit(
        &mut self,
        session_id: &str,
        terminal_id: u64,
        exit_code: Option<i32>,
    ) {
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
