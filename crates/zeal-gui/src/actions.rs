//! Pure, headless-testable UI decision helpers for Mission Control, Focus Mode,
//! Command Palette dispatch, destructive-action confirmations, terminal sizing,
//! keyboard routing, and untrusted text sanitization.

use crate::palette::PaletteAction;
use crate::right_pane::{RightPaneTab, build_terminal_input_command};
use crate::settings_model::{SettingsSection, provider_label};
use crate::state::GuiState;
use crate::terminal_model::{
    TermColor, TerminalInputModes, TerminalModifiers, encode_terminal_key, encode_terminal_paste,
};
use crate::theme::ThemeTokens;
use zeal_core::{ProviderId, SendShortcut};
use zeal_protocol::{BackendKind, ClientCommand, LlmProviderKind, WorkspaceRef};

/// Documented shortcut that always leaves terminal focus back to the composer.
pub const LEAVE_TERMINAL_KEY: &str = "f6";

const MIN_CENTER_WIDTH: f32 = 440.0;
const PANE_HANDLE_WIDTH: f32 = 6.0;
const MIN_LEFT_WIDTH: f32 = 180.0;
const DEFAULT_LEFT_WIDTH: f32 = 232.0;
const MAX_LEFT_WIDTH: f32 = 380.0;
const MIN_RIGHT_WIDTH: f32 = 240.0;
const DEFAULT_MAX_RIGHT_WIDTH: f32 = 440.0;

/// Which input target currently owns keyboard events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum InputFocus {
    #[default]
    Composer,
    /// No input, so that the movement keys of a preset scroll the conversation.
    Conversation,
    SideChatInput,
    Terminal,
    Search,
    ThreadFilter,
    ThreadRename,
    ProjectRename,
    LinkPrInput,
    BrowserAddress,
    BrowserPage,
    ActivityTrigger,
    ActivityPanel,
    PullReview,
    MessageAction,
}

impl InputFocus {
    /// Whether the input is in the Right Pane, so it loses the keys when that closes.
    #[must_use]
    pub const fn is_in_right_pane(self) -> bool {
        matches!(
            self,
            Self::SideChatInput
                | Self::Terminal
                | Self::BrowserAddress
                | Self::BrowserPage
                | Self::PullReview
        )
    }
}

/// Where the next key goes. An open modal takes keys from every other target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyTarget {
    Confirmation,
    Onboarding,
    NewProjectModal,
    Settings,
    Connections,
    PermissionReview,
    Palette,
    ModelSearch,
    BranchPicker,
    RightToolChooser,
    Terminal,
    Search,
    SideChat,
    ThreadFilter,
    ThreadRename,
    ProjectRename,
    LinkPrInput,
    BrowserAddress,
    /// The user has control of the page, and the page gets the keys.
    BrowserPage,
    ActivityTrigger,
    ActivityPanel,
    PullReview,
    MessageAction,
    Conversation,
    Composer,
}

/// Destructive or mutating action awaiting explicit in-window user confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingConfirmation {
    RewindCheckpoint {
        session_id: String,
        checkpoint_id: String,
        summary: String,
    },
    DiscardWorktree {
        worktree_id: String,
    },
    MergeWorktreeHunks {
        worktree_id: String,
        hunk_ids: Vec<String>,
        file_count: usize,
    },
    CloseTerminal {
        session_id: String,
    },
    RestartTerminal {
        session_id: String,
        rows: u16,
        cols: u16,
    },
    StopAgent {
        session_id: String,
        agent_id: String,
    },
    DeleteProviderApiKey {
        provider: LlmProviderKind,
    },
    RemoveAccount {
        backend: BackendKind,
        name: String,
    },
    CleanupOrphanWorktrees {
        workspace_root: String,
    },
    DeleteMemory {
        session_id: String,
        memory_id: String,
    },
    EnableAutoMode {
        session_id: Option<String>,
    },
    DisableProvider {
        provider: ProviderId,
        /// What else the change affects, one sentence each.
        notes: Vec<String>,
    },
    DeleteProject {
        workspace_root: String,
        display_name: String,
        session_ids: Vec<String>,
    },
    HideProject {
        display_name: String,
        session_ids: Vec<String>,
    },
    RelocateProject {
        from: String,
        to: String,
        session_ids: Vec<String>,
    },
    CloseRunningSideChat {
        session_id: String,
        tab_id: u64,
        question_seq: u64,
    },
    DiscardSettingsChanges,
    CloseWindowWithUnsavedSettings,
    RetryTurnWithSideEffects {
        session_id: String,
        turn_seq: u64,
        affected_tools: Vec<String>,
        ambiguous_tools: bool,
    },
}

impl PendingConfirmation {
    /// Short title rendered in the confirmation modal header.
    #[must_use]
    pub fn title(&self) -> &'static str {
        match self {
            Self::RewindCheckpoint { .. } => "Confirm Rewind",
            Self::DiscardWorktree { .. } => "Confirm Discard Worktree",
            Self::MergeWorktreeHunks { .. } => "Confirm Merge Hunks",
            Self::CloseTerminal { .. } => "Close Terminal",
            Self::RestartTerminal { .. } => "Restart Terminal",
            Self::StopAgent { .. } => "Stop Subagent",
            Self::DeleteProviderApiKey { .. } => "Delete API Key",
            Self::RemoveAccount { .. } => "Remove Account?",
            Self::CleanupOrphanWorktrees { .. } => "Clean Up Orphan Worktrees",
            Self::DeleteMemory { .. } => "Delete Memory",
            Self::EnableAutoMode { .. } => "Enable Auto Workspace Mode?",
            Self::DisableProvider { .. } => "Turn Off Provider?",
            Self::DeleteProject { .. } => "Delete Project",
            Self::HideProject { .. } => "Remove from Sidebar",
            Self::RelocateProject { .. } => "Move Chats to Folder",
            Self::CloseRunningSideChat { .. } => "Close Running Side Chat?",
            Self::DiscardSettingsChanges | Self::CloseWindowWithUnsavedSettings => {
                "Discard Unsaved Changes"
            }
            Self::RetryTurnWithSideEffects { .. } => "Retry May Repeat Changes",
        }
    }

    /// Label for the primary confirmation button in the modal.
    #[must_use]
    pub const fn confirm_label(&self) -> &'static str {
        match self {
            Self::EnableAutoMode { .. } => "I Understand, Enable Auto",
            Self::DisableProvider { .. } => "Turn Off",
            Self::RemoveAccount { .. } => "Remove Account",
            Self::DeleteProject { .. } => "Delete Project",
            Self::HideProject { .. } => "Archive Chats",
            Self::RelocateProject { .. } => "Move Chats",
            Self::CloseRunningSideChat { .. } => "Cancel & Close",
            Self::CloseWindowWithUnsavedSettings => "Discard & Close",
            Self::RetryTurnWithSideEffects { .. } => "Retry Anyway",
            _ => "Confirm",
        }
    }

    /// Plain-text description explaining what confirming will do.
    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::RewindCheckpoint {
                checkpoint_id,
                summary,
                ..
            } => format!(
                "Rewind workspace files and conversation to checkpoint {} ({}). A safety snapshot will be saved first.",
                sanitize_single_line(checkpoint_id),
                sanitize_single_line(summary)
            ),
            Self::DiscardWorktree { worktree_id } => format!(
                "Permanently discard worktree {} and all unmerged changes inside it.",
                sanitize_single_line(worktree_id)
            ),
            Self::MergeWorktreeHunks {
                worktree_id,
                hunk_ids,
                file_count,
            } => format!(
                "Apply {} selected hunk(s) across {} file(s) from worktree {} into the primary checkout.",
                hunk_ids.len(),
                file_count,
                sanitize_single_line(worktree_id)
            ),
            Self::CloseTerminal { .. } | Self::RestartTerminal { .. } => {
                "A shell is running in this terminal. It ends, with everything it started."
                    .to_string()
            }
            Self::StopAgent { agent_id, .. } => format!(
                "Stops delegated subagent {} and any nested child agents without cancelling the parent turn.",
                sanitize_single_line(agent_id)
            ),
            Self::DeleteProviderApiKey { provider } => format!(
                "Remove the stored {} API key from the OS keychain.",
                provider_label(*provider)
            ),
            Self::CleanupOrphanWorktrees { workspace_root } => format!(
                "Remove unused, clean Zeal worktrees under {}. Dirty or active worktrees are kept.",
                sanitize_single_line(workspace_root)
            ),
            Self::DeleteMemory { .. } => {
                "Permanently delete this persisted memory entry.".to_string()
            }
            Self::EnableAutoMode { .. } => "In Auto mode, Zeal can edit workspace files and run allowlisted commands automatically without asking for approval each time. Only enable this in trusted repositories where you can review or revert changes with Git.\n\nYou only need to confirm this once for all current and future chats.".to_string(),
            Self::RemoveAccount { name, .. } => {
                let name = sanitize_single_line(name);
                format!(
                    "Zeal forgets \"{name}\". Its folder, sign-in and chats stay. Chats that use it cannot continue until you add the folder again or switch them. To sign out too, cancel and sign out first."
                )
            }
            Self::DisableProvider { provider, notes } => {
                let name = sanitize_single_line(&provider.label());
                let mut text = format!(
                    "New chats, background tasks, reviews and subagents will stop using {name}. Existing chats keep working and running work finishes. Queued tasks that need {name} wait until you turn it back on. Your sign-in and API keys are kept, and Zeal won't move this work to a paid API."
                );
                for note in notes {
                    text.push_str("\n\n");
                    text.push_str(&sanitize_single_line(note));
                }
                text
            }
            Self::DeleteProject {
                display_name,
                session_ids,
                ..
            } => format!(
                "Remove project \"{}\" and permanently delete its {} chat session(s) from Zeal. Files on disk will not be modified.",
                sanitize_single_line(display_name),
                session_ids.len()
            ),
            Self::HideProject {
                display_name,
                session_ids,
            } => format!(
                "Archive the {} chat(s) of \"{}\". The project leaves the sidebar. Chats and files are kept, and you can restore chats in Archived Chats.",
                session_ids.len(),
                sanitize_single_line(display_name)
            ),
            Self::RelocateProject {
                from,
                to,
                session_ids,
            } => format!(
                "Move {} chat(s) from {} to {}. No files are moved or changed, and the new folder is not trusted by this.",
                session_ids.len(),
                sanitize_single_line(from),
                sanitize_single_line(to)
            ),
            Self::CloseRunningSideChat { .. } => {
                "This Side Chat is still waiting for an answer. Cancelling and closing it discards this draft and stops the request. Keep it open to continue waiting."
                    .to_string()
            }
            Self::DiscardSettingsChanges => {
                "You have unsaved edits in Settings. Close and discard them?".to_string()
            }
            Self::CloseWindowWithUnsavedSettings => {
                "You have unsaved changes in Settings. Close Zeal and discard them?".to_string()
            }
            Self::RetryTurnWithSideEffects {
                affected_tools,
                ambiguous_tools,
                ..
            } => format!(
                "This turn already used tools that can change something: {}.{} A retry runs the whole message again, so these changes can happen twice. Continue goes on from where it stopped.",
                sanitize_single_line(&affected_tools.join(", ")),
                if *ambiguous_tools {
                    " Some may not have finished, so their result is unknown."
                } else {
                    ""
                }
            ),
        }
    }

    /// Whether an event reports the end of this action, so that nothing else that changes
    /// files can start before.
    #[must_use]
    pub const fn reports_completion(&self) -> bool {
        matches!(
            self,
            Self::RewindCheckpoint { .. }
                | Self::DiscardWorktree { .. }
                | Self::MergeWorktreeHunks { .. }
        )
    }

    /// Converts the confirmed action into its wire [`ClientCommand`]s.
    #[must_use]
    pub fn into_commands(self) -> Vec<ClientCommand> {
        let command = match self {
            Self::RewindCheckpoint {
                session_id,
                checkpoint_id,
                ..
            } => ClientCommand::RestoreCheckpoint {
                session_id,
                checkpoint_id,
            },
            Self::DiscardWorktree { worktree_id } => ClientCommand::RemoveWorktree {
                worktree_id,
                force: true,
            },
            Self::MergeWorktreeHunks {
                worktree_id,
                hunk_ids,
                ..
            } => ClientCommand::ApplyWorktreeHunks {
                worktree_id,
                selected_hunk_ids: hunk_ids,
            },
            Self::CloseTerminal { session_id } => ClientCommand::CloseTerminal { session_id },
            Self::RestartTerminal {
                session_id,
                rows,
                cols,
            } => {
                return vec![
                    ClientCommand::CloseTerminal {
                        session_id: session_id.clone(),
                    },
                    ClientCommand::StartTerminal {
                        session_id,
                        cols,
                        rows,
                    },
                ];
            }
            Self::StopAgent {
                session_id,
                agent_id,
            } => ClientCommand::CancelAgent {
                session_id,
                agent_id,
            },
            Self::RetryTurnWithSideEffects {
                session_id,
                turn_seq,
                ..
            } => ClientCommand::RetryTurn {
                session_id,
                turn_seq,
            },
            Self::DeleteProviderApiKey { provider } => {
                ClientCommand::DeleteProviderApiKey { provider }
            }
            Self::CleanupOrphanWorktrees { workspace_root } => {
                return vec![
                    ClientCommand::CleanupOrphanWorktrees {
                        workspace_root: workspace_root.clone(),
                    },
                    ClientCommand::GetDiskUsage { workspace_root },
                ];
            }
            Self::DeleteMemory {
                session_id,
                memory_id,
            } => ClientCommand::DeleteMemory {
                session_id,
                memory_id,
            },
            Self::EnableAutoMode { session_id } => {
                return session_id
                    .map(|session_id| ClientCommand::SetAutonomyMode {
                        session_id,
                        mode: zeal_protocol::AutonomyMode::AutoWorkspace,
                    })
                    .into_iter()
                    .collect();
            }
            Self::DeleteProject { session_ids, .. } => {
                return session_ids
                    .into_iter()
                    .map(|session_id| ClientCommand::DeleteSession { session_id })
                    .collect();
            }
            Self::HideProject { session_ids, .. } => {
                return session_ids
                    .into_iter()
                    .map(|session_id| ClientCommand::ArchiveSession {
                        session_id,
                        archived: true,
                    })
                    .collect();
            }
            Self::RelocateProject {
                to, session_ids, ..
            } => {
                return session_ids
                    .into_iter()
                    .map(|session_id| ClientCommand::MoveSessionWorkspace {
                        session_id,
                        workspace_root: to.clone(),
                    })
                    .collect();
            }
            Self::CloseRunningSideChat {
                session_id,
                question_seq,
                ..
            } => ClientCommand::CancelSideChat {
                session_id,
                question_seq: Some(question_seq),
            },
            // The save needs the loaded settings; `confirm_pending_action` builds it.
            Self::DisableProvider { .. } | Self::RemoveAccount { .. } => return Vec::new(),
            Self::DiscardSettingsChanges | Self::CloseWindowWithUnsavedSettings => {
                return Vec::new();
            }
        };
        vec![command]
    }
}

/// Result of dispatching a confirmed [`PaletteAction`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PaletteDispatch {
    pub commands: Vec<ClientCommand>,
    pub focus_terminal: bool,
}

/// Decision for a key event while the embedded terminal owns keyboard focus.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalKeyDecision {
    LeaveTerminal,
    Send(ClientCommand),
    Ignore,
}

/// Routes a key event while the terminal has focus.
///
/// `F6` always leaves the terminal. All other keys (including `Ctrl+C`,
/// `Ctrl+K`, `Tab`, and `Escape`) are encoded and forwarded to the PTY.
#[must_use]
pub fn route_terminal_key(
    key: &str,
    mods: TerminalModifiers,
    text: Option<&str>,
    session_id: &str,
    modes: TerminalInputModes,
) -> TerminalKeyDecision {
    if key.eq_ignore_ascii_case(LEAVE_TERMINAL_KEY) && !mods.ctrl && !mods.alt && !mods.shift {
        return TerminalKeyDecision::LeaveTerminal;
    }
    let Some(bytes) = encode_terminal_key(key, mods, text, modes) else {
        return TerminalKeyDecision::Ignore;
    };
    let data = String::from_utf8_lossy(&bytes).into_owned();
    TerminalKeyDecision::Send(build_terminal_input_command(session_id.to_string(), data))
}

/// Encodes clipboard text for pasting into the focused terminal.
#[must_use]
pub fn build_terminal_paste_command(
    session_id: &str,
    text: &str,
    bracketed_paste: bool,
) -> ClientCommand {
    let bytes = encode_terminal_paste(text, bracketed_paste);
    let data = String::from_utf8_lossy(&bytes).into_owned();
    build_terminal_input_command(session_id.to_string(), data)
}

#[inline]
fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Strips unsafe C0/C1 control characters (preserving `\n` and `\t`) and Unicode
/// bidirectional override/isolate characters from untrusted text.
#[must_use]
pub fn sanitize_untrusted_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if is_bidi_control(ch) {
            continue;
        }
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// Sanitizes untrusted text for single-line labels (collapsing newlines/tabs to
/// spaces and removing control and bidi characters).
#[must_use]
pub fn sanitize_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if is_bidi_control(ch) {
            continue;
        }
        if ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// Whether `ch` changes how text looks without being visible itself.
fn is_hidden(ch: char) -> bool {
    is_bidi_control(ch)
        || ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200D}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{2060}'..='\u{2065}'
                | '\u{206A}'..='\u{206F}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// One line of code for a review: characters that cannot be seen are written out, such as
/// `<U+202E>`, because the file gets them all the same.
#[must_use]
pub fn reveal_hidden_characters(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for ch in line.chars() {
        if ch == '\t' {
            out.push_str("    ");
        } else if is_hidden(ch) {
            out.push_str(&format!("<U+{:04X}>", u32::from(ch)));
        } else {
            out.push(ch);
        }
    }
    out
}

/// [`reveal_hidden_characters`] for the Files viewer and Review, where a tab
/// advances to the next multiple of `tab_width` columns.
#[must_use]
pub fn reveal_with_tabs(line: &str, tab_width: u8) -> String {
    let width = usize::from(tab_width.max(1));
    let mut out = String::with_capacity(line.len());
    let mut column = 0;
    for (idx, part) in line.split('\t').enumerate() {
        if idx > 0 {
            let spaces = width - column % width;
            out.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        }
        let shown = reveal_hidden_characters(part);
        column += shown
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum::<usize>();
        out.push_str(&shown);
    }
    out
}

/// Splits `line` so that every part fits into `cols` columns of a monospace font. Counts
/// characters outside ASCII as wide.
#[must_use]
pub fn wrap_columns(line: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(2);
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut used = 0;
    for ch in line.chars() {
        let width = if ch.is_ascii() { 1 } else { 2 };
        if used + width > cols {
            parts.push(std::mem::take(&mut part));
            used = 0;
        }
        part.push(ch);
        used += width;
    }
    parts.push(part);
    parts
}

/// Computes `(left_width, right_width)` in logical pixels so the centered chat
/// canvas always keeps a usable minimum width even at 900 px window width.
#[must_use]
pub fn compute_pane_widths(window_width: f32, left_open: bool, right_open: bool) -> (f32, f32) {
    compute_pane_widths_with_overrides(window_width, left_open, right_open, None, None)
}

/// Computes `(left_width, right_width)` honoring optional user-dragged width
/// overrides while preserving each pane's min/max bounds and the minimum
/// center canvas width.
#[must_use]
pub fn compute_pane_widths_with_overrides(
    window_width: f32,
    left_open: bool,
    right_open: bool,
    left_override: Option<f32>,
    right_override: Option<f32>,
) -> (f32, f32) {
    let mut left = if left_open {
        left_override
            .unwrap_or(DEFAULT_LEFT_WIDTH)
            .clamp(MIN_LEFT_WIDTH, MAX_LEFT_WIDTH)
    } else {
        0.0
    };
    let handle_overhead = if left_open { PANE_HANDLE_WIDTH } else { 0.0 }
        + if right_open { PANE_HANDLE_WIDTH } else { 0.0 };
    let available_for_panes = (window_width - MIN_CENTER_WIDTH - handle_overhead).max(0.0);
    let mut right = if right_open {
        let desired = right_override.unwrap_or_else(|| {
            (window_width * 0.34).clamp(MIN_RIGHT_WIDTH, DEFAULT_MAX_RIGHT_WIDTH)
        });
        let max_for_right = (available_for_panes - if left_open { MIN_LEFT_WIDTH } else { 0.0 })
            .max(MIN_RIGHT_WIDTH);
        desired.clamp(MIN_RIGHT_WIDTH, max_for_right)
    } else {
        0.0
    };
    let total = left + right;
    if total > available_for_panes && total > 0.0 {
        if left_open && right_open {
            // Shrink the right pane down toward its minimum first so a wide
            // right pane does not squish the chat canvas or left sidebar when
            // the window is unmaximized or narrowed.
            let right_shrink = (right - MIN_RIGHT_WIDTH)
                .max(0.0)
                .min(total - available_for_panes);
            right -= right_shrink;

            let remaining_excess = (left + right - available_for_panes).max(0.0);
            if remaining_excess > 0.0 {
                let left_shrink = (left - MIN_LEFT_WIDTH).max(0.0).min(remaining_excess);
                left -= left_shrink;
            }

            let still_over = (left + right - available_for_panes).max(0.0);
            if still_over > 0.0 && (left + right) > 0.0 {
                let scale = available_for_panes / (left + right);
                left *= scale;
                right = (available_for_panes - left).max(0.0);
            }
        } else if left_open {
            left = available_for_panes.min(left);
        } else if right_open {
            right = available_for_panes.min(right);
        }
    }
    (left.floor(), right.floor())
}

/// Clamps a dragged left-pane width given the pointer's X coordinate, window
/// width, and current right-pane width so the center canvas stays usable.
#[must_use]
pub fn clamp_dragged_left_width(pointer_x: f32, window_width: f32, right_width: f32) -> f32 {
    let max_for_window = (window_width - MIN_CENTER_WIDTH - right_width).max(MIN_LEFT_WIDTH);
    let upper = MAX_LEFT_WIDTH.min(max_for_window).max(MIN_LEFT_WIDTH);
    pointer_x.clamp(MIN_LEFT_WIDTH, upper).floor()
}

/// Clamps a dragged right-pane width given the pointer's X coordinate, window
/// width, and current left-pane width so the center canvas and chrome stay usable.
/// Allows dragging past 640 px when the window has room for dual-tool splits.
#[must_use]
pub fn clamp_dragged_right_width(pointer_x: f32, window_width: f32, left_width: f32) -> f32 {
    let desired = window_width - pointer_x;
    let handle_overhead = if left_width > 0.0 {
        PANE_HANDLE_WIDTH * 2.0
    } else {
        PANE_HANDLE_WIDTH
    };
    let max_for_window =
        (window_width - MIN_CENTER_WIDTH - left_width - handle_overhead).max(MIN_RIGHT_WIDTH);
    desired.clamp(MIN_RIGHT_WIDTH, max_for_window).floor()
}

/// Result of pressing `Enter` in the main composer or side chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerEnterAction {
    /// Do nothing (e.g. IME composition confirmation, Alt+Enter, or key repeat on submit).
    Ignore,
    /// Insert a literal newline (`\n`).
    Newline,
    /// Submit the current prompt.
    Submit,
}

/// Classifies an `Enter` keypress for both main composer and side chat according
/// to `[desktop] send_shortcut`, preserving `Shift+Enter` newlines and IME safety.
#[must_use]
pub const fn classify_composer_enter(
    shortcut: SendShortcut,
    shift: bool,
    primary_mod: bool,
    alt: bool,
    is_ime: bool,
    is_held: bool,
) -> ComposerEnterAction {
    if is_ime || alt {
        return ComposerEnterAction::Ignore;
    }
    if shift {
        return ComposerEnterAction::Newline;
    }
    match shortcut {
        SendShortcut::Enter => {
            if !primary_mod && !is_held {
                ComposerEnterAction::Submit
            } else {
                ComposerEnterAction::Ignore
            }
        }
        SendShortcut::CtrlEnter => {
            if primary_mod {
                if !is_held {
                    ComposerEnterAction::Submit
                } else {
                    ComposerEnterAction::Ignore
                }
            } else {
                ComposerEnterAction::Newline
            }
        }
    }
}

/// Computes terminal `(rows, cols)` from the available pane pixel dimensions
/// and monospace cell metrics.
#[must_use]
pub fn compute_terminal_grid(
    pane_width_px: f32,
    pane_height_px: f32,
    cell_width_px: f32,
    cell_height_px: f32,
) -> (u16, u16) {
    let cw = cell_width_px.max(1.0);
    let ch = cell_height_px.max(1.0);
    let cols = (pane_width_px.max(0.0) / cw).floor().clamp(2.0, 500.0) as u16;
    let rows = (pane_height_px.max(0.0) / ch).floor().clamp(2.0, 200.0) as u16;
    (rows, cols)
}

/// Returns the refresh commands to send when the Left Pane is opened.
#[must_use]
pub fn commands_for_left_pane_open(_state: &GuiState) -> Vec<ClientCommand> {
    vec![
        ClientCommand::ListSessions,
        ClientCommand::ListTasks,
        ClientCommand::ListSubagents { session_id: None },
        ClientCommand::CheckProviderHealth,
    ]
}

/// Returns the data-fetch commands to send when selecting or opening a Right
/// Pane tab for the active session.
#[must_use]
pub fn commands_for_right_tab(
    state: &mut GuiState,
    tab: RightPaneTab,
    term_rows: u16,
    term_cols: u16,
) -> Vec<ClientCommand> {
    let Some(session_id) = state.active_session_id.clone() else {
        return Vec::new();
    };
    match tab {
        // The page is watched while its tab is visible: `GuiState::sync_browser_watch`.
        RightPaneTab::SideChat | RightPaneTab::Browser => Vec::new(),
        RightPaneTab::Diffs => {
            let mut cmds = vec![ClientCommand::ListWorktrees { session_id }];
            if let Some(cmd) = state.request_summary_refresh() {
                cmds.push(cmd);
            }
            if let Some(cmd) = state.request_branch_refresh() {
                cmds.push(cmd);
            }
            if let Some(wt) = state.active_worktree_id.clone() {
                state
                    .right_pane
                    .active_diffs_mut()
                    .expect_worktree(Some(wt.clone()));
                cmds.push(ClientCommand::GetWorktreeDiff { worktree_id: wt });
            }
            cmds
        }
        RightPaneTab::Files => {
            let tab_id = state.right_pane.active_files_tab_id();
            let dir = state.right_pane.active_files().current_dir.clone();
            state.right_pane.active_files_mut().expect_dir(dir.clone());
            let cmd = state.track_file_command(
                tab_id,
                ClientCommand::ListWorkspaceFiles {
                    session_id,
                    path: dir,
                    request_id: None,
                },
            );
            vec![cmd]
        }
        RightPaneTab::Pull => Vec::new(),
        RightPaneTab::Checkpoints => vec![ClientCommand::ListCheckpoints { session_id }],
        RightPaneTab::Terminal => {
            if !state.has_workspace() {
                return Vec::new();
            }
            let term_key = state.right_pane.active_terminal_key(&session_id);
            if state.right_pane.terminal_for_session(&term_key).is_none() {
                let rows = term_rows.max(2);
                let cols = term_cols.max(2);
                state.right_pane.open_terminal(&term_key, rows, cols);
                vec![ClientCommand::StartTerminal {
                    session_id: term_key,
                    cols,
                    rows,
                }]
            } else {
                Vec::new()
            }
        }
    }
}

/// Returns the commands that load everything shown for `session_id`, which was just opened or
/// connected to again.
#[must_use]
pub fn commands_for_session(
    state: &mut GuiState,
    session_id: &str,
    term_rows: u16,
    term_cols: u16,
) -> Vec<ClientCommand> {
    let session_id = session_id.to_string();
    let mut commands = vec![
        // From the start, so returning to a session on the same connection shows its history.
        ClientCommand::ResyncSession {
            session_id: session_id.clone(),
        },
        ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Session {
                session_id: session_id.clone(),
            },
        },
        ClientCommand::ListWorktrees {
            session_id: session_id.clone(),
        },
        ClientCommand::ListSubagents {
            session_id: Some(session_id),
        },
        ClientCommand::ListTasks,
    ];
    if state.has_workspace() {
        commands.push(ClientCommand::GetWorkspaceInfo {
            workspace_root: state.workspace_root.clone(),
        });
    }
    if let Some(cmd) = state.request_summary_refresh() {
        commands.push(cmd);
    }
    if let Some(cmd) = state.request_branch_refresh() {
        commands.push(cmd);
    }
    commands.push(state.request_pulls(false));
    // The diff follows once the worktrees are known.
    if state.right_pane_open
        && let Some(tab) = state.right_pane.visible_tab()
        && tab != RightPaneTab::Diffs
    {
        commands.extend(commands_for_right_tab(state, tab, term_rows, term_cols));
    }
    if state.settings.open {
        let session_id = state.active_session_id.clone();
        commands.extend(
            state
                .settings
                .refresh_commands(session_id.as_deref(), &state.workspace_root),
        );
    }
    commands
}

/// Applies a [`PaletteAction`] to `state` and returns the [`ClientCommand`]s to
/// send over `GuiBridge`.
#[must_use]
pub fn apply_palette_action(
    state: &mut GuiState,
    action: PaletteAction,
    term_rows: u16,
    term_cols: u16,
) -> PaletteDispatch {
    let mut dispatch = PaletteDispatch::default();
    match action {
        PaletteAction::NewSession => {
            if !state.has_workspace() {
                return dispatch;
            }
            if state.can_reuse_active_blank_session(&state.workspace_root) {
                state.focus_composer();
                return dispatch;
            }
            let backend = Some(state.active_backend);
            let model = state.model.clone();
            let autonomy_mode = Some(state.autonomy_mode);
            let acp_agent = state.acp_agent.clone();
            let reasoning_effort = state.reasoning_effort.clone();
            let workspace_root = state.workspace_root.clone();
            state.begin_new_session();
            dispatch.commands.push(ClientCommand::CreateSession {
                account: None,
                workspace_root,
                title: None,
                backend,
                model,
                autonomy_mode,
                acp_agent,
                reasoning_effort,
            });
        }
        PaletteAction::SwitchSession(session_id) => {
            state.search_open = false;
            state.select_session(session_id.clone());
            dispatch.commands = commands_for_session(state, &session_id, term_rows, term_cols);
        }
        PaletteAction::OpenSideChat => {
            state.right_pane_open = true;
            state.saved_panes_before_focus = None;
            state.right_pane.open_tab(RightPaneTab::SideChat);
            dispatch.commands =
                commands_for_right_tab(state, RightPaneTab::SideChat, term_rows, term_cols);
        }
        PaletteAction::OpenDiffs => {
            state.right_pane_open = true;
            state.saved_panes_before_focus = None;
            state.right_pane.open_tab(RightPaneTab::Diffs);
            dispatch.commands =
                commands_for_right_tab(state, RightPaneTab::Diffs, term_rows, term_cols);
        }
        PaletteAction::OpenFiles => {
            state.right_pane_open = true;
            state.saved_panes_before_focus = None;
            state.right_pane.open_tab(RightPaneTab::Files);
            dispatch.commands =
                commands_for_right_tab(state, RightPaneTab::Files, term_rows, term_cols);
        }
        PaletteAction::OpenCheckpoints => {
            state.right_pane_open = true;
            state.saved_panes_before_focus = None;
            state.right_pane.open_tab(RightPaneTab::Checkpoints);
            dispatch.commands =
                commands_for_right_tab(state, RightPaneTab::Checkpoints, term_rows, term_cols);
        }
        PaletteAction::OpenTerminal => {
            state.right_pane_open = true;
            state.saved_panes_before_focus = None;
            state.right_pane.open_tab(RightPaneTab::Terminal);
            dispatch.focus_terminal = true;
            dispatch.commands =
                commands_for_right_tab(state, RightPaneTab::Terminal, term_rows, term_cols);
        }
        PaletteAction::ToggleLeftPane => {
            state.toggle_left_pane();
            if state.left_pane_open {
                dispatch.commands = commands_for_left_pane_open(state);
            }
        }
        PaletteAction::ToggleRightPane => {
            state.toggle_right_pane();
            if state.right_pane_open
                && let Some(tab) = state.right_pane.visible_tab()
            {
                dispatch.commands = commands_for_right_tab(state, tab, term_rows, term_cols);
            }
        }
        PaletteAction::ToggleFocusMode => {
            state.toggle_focus_mode();
            if state.left_pane_open {
                dispatch.commands.extend(commands_for_left_pane_open(state));
            }
            if state.right_pane_open
                && let Some(tab) = state.right_pane.visible_tab()
            {
                dispatch
                    .commands
                    .extend(commands_for_right_tab(state, tab, term_rows, term_cols));
            }
        }
        PaletteAction::StopTurn => dispatch.commands.extend(state.stop_turn()),
        // The view owns the connection.
        PaletteAction::ReconnectDaemon => {}
        PaletteAction::SwitchBackendHandoff => {
            if let Some(session_id) = state.active_session_id.clone() {
                let target_backend = match state.active_backend {
                    BackendKind::Claude => BackendKind::Codex,
                    BackendKind::Codex => BackendKind::Native,
                    BackendKind::Native | BackendKind::Acp | BackendKind::Echo => {
                        BackendKind::Claude
                    }
                };
                let groups = state.visible_model_groups();
                let catalog = crate::models::curated_catalog(
                    &state.available_backends,
                    &state.provider_models,
                );
                let target_spec = crate::models::resolve_active_model(
                    &groups,
                    target_backend,
                    None,
                    None,
                    &catalog,
                );
                let target_reasoning_effort = crate::models::reasoning_for_selection(
                    &target_spec,
                    state.active_reasoning_level(),
                )
                .map(|lvl| lvl.as_wire_str().to_string());
                state.pin_side_targets();
                dispatch.commands.push(ClientCommand::SwitchBackend {
                    session_id,
                    target_backend,
                    target_model: None,
                    target_acp_agent: None,
                    target_reasoning_effort,
                    reason: Some("Switched via Command Palette".to_string()),
                    target_account: None,
                });
            }
        }
        PaletteAction::SetAutonomyMode(mode) => {
            if mode == zeal_protocol::AutonomyMode::AutoWorkspace && !state.auto_mode_acknowledged {
                state.request_confirmation(PendingConfirmation::EnableAutoMode {
                    session_id: state.active_session_id.clone(),
                });
            } else if let Some(session_id) = state.active_session_id.clone() {
                dispatch
                    .commands
                    .push(ClientCommand::SetAutonomyMode { session_id, mode });
            } else {
                state.autonomy_mode = mode;
            }
        }
        PaletteAction::CompactSession => {
            if let Some(session_id) = state.active_session_id.clone() {
                dispatch
                    .commands
                    .push(ClientCommand::CompactSession { session_id });
            }
        }
        PaletteAction::OpenSettings => {
            let section = state.settings.section;
            dispatch.commands = state.open_settings(section);
        }
        PaletteAction::OpenSettingsSection(section) => {
            state.settings.raw_editor_open = false;
            dispatch.commands = state.open_settings(section);
        }
        PaletteAction::OpenRawConfig => {
            let section = state.settings.section;
            dispatch.commands = state.open_settings(section);
            state.settings.open_raw_editor();
        }
        PaletteAction::OpenProfile => {
            state.settings.raw_editor_open = false;
            dispatch.commands = state.open_settings(SettingsSection::Profile);
        }
        PaletteAction::OpenSkillsHub => {
            state.settings.raw_editor_open = false;
            dispatch.commands = state.open_settings(SettingsSection::SkillsHub);
        }
        PaletteAction::OpenConnections => {
            dispatch.commands = state.open_connections_hub(crate::connections::HubOrigin::Palette);
        }
        PaletteAction::OpenFile(path) => {
            state.right_pane_open = true;
            state.saved_panes_before_focus = None;
            state.right_pane.open_tab(RightPaneTab::Files);
            if let Some(session_id) = state.active_session_id.clone() {
                let tab_id = state.right_pane.active_files_tab_id();
                let command = state
                    .right_pane
                    .active_files_mut()
                    .read_page(&session_id, path, 1);
                let command = state.track_file_command(tab_id, command);
                dispatch.commands.push(command);
            }
        }
    }
    dispatch
}

/// Converts a [`TermColor`] into a packed `0xRRGGBBAA` color using `tokens`.
#[must_use]
pub fn term_color_packed(color: TermColor, is_fg: bool, tokens: &ThemeTokens) -> u32 {
    match color {
        TermColor::Default => {
            if is_fg {
                tokens.terminal_fg
            } else {
                // The pane's own background, so the terminal is not a box inside it.
                tokens.surface_chrome
            }
        }
        TermColor::Rgb(r, g, b) => pack_rgb(r, g, b),
        TermColor::Indexed(idx) => ansi_256_packed(idx),
    }
}

#[inline]
const fn pack_rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xFF
}

#[inline]
const fn cube_channel(c: u8) -> u8 {
    if c == 0 { 0 } else { 55 + c * 40 }
}

const fn ansi_256_packed(idx: u8) -> u32 {
    match idx {
        0 => 0x1E222AFF,
        1 => 0xE06C75FF,
        2 => 0x98C379FF,
        3 => 0xE5C07BFF,
        4 => 0x61AFEFFFu32,
        5 => 0xC678DDFF,
        6 => 0x56B6C2FF,
        7 => 0xABB2BFFF,
        8 => 0x5C6370FF,
        9 => 0xF07178FF,
        10 => 0xA9DC76FF,
        11 => 0xFFD866FF,
        12 => 0x78DCE8FF,
        13 => 0xAB9DF2FF,
        14 => 0x89DDFFFF,
        15 => 0xFFFFFFFF,
        16..=231 => {
            let v = idx - 16;
            let r = v / 36;
            let g = (v % 36) / 6;
            let b = v % 6;
            pack_rgb(cube_channel(r), cube_channel(g), cube_channel(b))
        }
        232..=255 => {
            let level = 8 + (idx - 232) * 10;
            pack_rgb(level, level, level)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_terminal_key_leaves_on_f6_and_forwards_ctrl_c_ctrl_k_tab_escape() {
        let modes = TerminalInputModes::default();
        let none = TerminalModifiers::default();
        let ctrl = TerminalModifiers {
            ctrl: true,
            ..Default::default()
        };

        assert_eq!(
            route_terminal_key("f6", none, None, "s1", modes),
            TerminalKeyDecision::LeaveTerminal
        );
        assert!(matches!(
            route_terminal_key("c", ctrl, None, "s1", modes),
            TerminalKeyDecision::Send(ClientCommand::RunTerminalInput { ref session_id, .. })
            if session_id == "s1"
        ));
        assert!(matches!(
            route_terminal_key("k", ctrl, None, "s1", modes),
            TerminalKeyDecision::Send(ClientCommand::RunTerminalInput { .. })
        ));
        assert!(matches!(
            route_terminal_key("tab", none, None, "s1", modes),
            TerminalKeyDecision::Send(ClientCommand::RunTerminalInput { .. })
        ));
        assert!(matches!(
            route_terminal_key("escape", none, None, "s1", modes),
            TerminalKeyDecision::Send(ClientCommand::RunTerminalInput { .. })
        ));
    }

    #[test]
    fn code_shows_what_is_hidden_and_wraps() {
        assert_eq!(
            reveal_hidden_characters("a\u{202E}b\u{200B}\tc\x1b"),
            "a<U+202E>b<U+200B>    c<U+001B>"
        );
        for hidden in [
            '\u{AD}',
            '\u{61C}',
            '\u{2028}',
            '\u{2800}',
            '\u{3164}',
            '\u{FE0F}',
            '\u{FEFF}',
            '\u{1D173}',
            '\u{E0041}',
            '\u{E0100}',
        ] {
            assert_eq!(
                reveal_hidden_characters(&hidden.to_string()),
                format!("<U+{:04X}>", u32::from(hidden))
            );
        }
        assert_eq!(wrap_columns("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap_columns("ab漢c", 4), ["ab漢", "c"]);
        assert_eq!(wrap_columns("", 4), [""]);
        assert_eq!(wrap_columns("漢", 0), ["漢"]);
    }

    #[test]
    fn dragged_pane_widths_respect_min_max_and_center_canvas() {
        assert_eq!(
            clamp_dragged_left_width(50.0, 1400.0, 320.0),
            MIN_LEFT_WIDTH
        );
        assert_eq!(
            clamp_dragged_left_width(600.0, 1400.0, 320.0),
            MAX_LEFT_WIDTH
        );
        // Narrow window caps left pane so center retains MIN_CENTER_WIDTH.
        assert_eq!(clamp_dragged_left_width(350.0, 960.0, 300.0), 220.0);

        assert_eq!(
            clamp_dragged_right_width(1350.0, 1400.0, 232.0),
            MIN_RIGHT_WIDTH
        );
        // Wide window allows dragging past the old 640 px cap while keeping MIN_CENTER_WIDTH.
        assert_eq!(clamp_dragged_right_width(500.0, 1400.0, 232.0), 716.0);
        assert_eq!(clamp_dragged_right_width(200.0, 960.0, 232.0), 276.0);

        let (left, right) =
            compute_pane_widths_with_overrides(1400.0, true, true, Some(310.0), Some(520.0));
        assert_eq!(left, 310.0);
        assert_eq!(right, 520.0);

        // When unmaximizing a window with a wide right pane, shrink the right
        // pane first and always preserve MIN_CENTER_WIDTH for the chat canvas.
        let (narrow_left, narrow_right) =
            compute_pane_widths_with_overrides(1000.0, true, true, Some(232.0), Some(640.0));
        assert_eq!(narrow_left, 232.0);
        assert_eq!(narrow_right, 316.0);
        assert!(1000.0 - narrow_left - narrow_right - 12.0 >= MIN_CENTER_WIDTH);
    }

    #[test]
    fn auto_mode_requires_one_time_confirmation_then_applies_immediately() {
        let mut state = GuiState::new("C:\\repo".to_string());
        state.select_session("s1".to_string());
        assert!(!state.auto_mode_acknowledged);

        // First switch to Auto opens the one-time warning modal instead of sending immediately.
        let first = apply_palette_action(
            &mut state,
            PaletteAction::SetAutonomyMode(zeal_protocol::AutonomyMode::AutoWorkspace),
            24,
            80,
        );
        assert!(first.commands.is_empty());
        assert_eq!(
            state.pending_confirmation,
            Some(PendingConfirmation::EnableAutoMode {
                session_id: Some("s1".to_string()),
            })
        );

        // Confirming marks acknowledgment and dispatches SetAutonomyMode.
        let confirmed_cmds = state.confirm_pending_action();
        assert!(state.auto_mode_acknowledged);
        assert!(confirmed_cmds.iter().any(|c| matches!(
            c,
            ClientCommand::SetAutonomyMode {
                session_id,
                mode: zeal_protocol::AutonomyMode::AutoWorkspace,
            } if session_id == "s1"
        )));

        // Switching another thread to Auto no longer prompts.
        state.select_session("s2".to_string());
        let second = apply_palette_action(
            &mut state,
            PaletteAction::SetAutonomyMode(zeal_protocol::AutonomyMode::AutoWorkspace),
            24,
            80,
        );
        assert!(state.pending_confirmation.is_none());
        assert!(second.commands.iter().any(|c| matches!(
            c,
            ClientCommand::SetAutonomyMode {
                session_id,
                mode: zeal_protocol::AutonomyMode::AutoWorkspace,
            } if session_id == "s2"
        )));
    }
}
