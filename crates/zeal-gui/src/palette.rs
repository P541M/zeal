//! Keyboard-first Command Palette (`Ctrl/Cmd+K`) state and fuzzy matcher.

use crate::settings_model::SettingsSection;
use zeal_protocol::{AutonomyMode, SessionSummary};

/// Action dispatched when the user confirms a Command Palette entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    NewSession,
    SwitchSession(String),
    OpenSideChat,
    OpenDiffs,
    OpenFiles,
    OpenCheckpoints,
    OpenTerminal,
    ToggleLeftPane,
    ToggleRightPane,
    ToggleFocusMode,
    SwitchBackendHandoff,
    SetAutonomyMode(AutonomyMode),
    CompactSession,
    StopTurn,
    ReconnectDaemon,
    OpenSettings,
    OpenSettingsSection(SettingsSection),
    OpenRawConfig,
    OpenProfile,
    OpenSkillsHub,
    OpenConnections,
    OpenFile(String),
}

/// Direction of a keyboard selection movement inside the Command Palette list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteNavDirection {
    Up,
    Down,
    Nearest,
}

/// One-shot scroll reveal request produced by Command Palette state transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteRevealRequest {
    ResetTop,
    RevealSelected { direction: PaletteNavDirection },
}

/// Pure scroll adjustment plan derived from viewport geometry and a reveal request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteScrollPlan {
    KeepCurrent,
    ResetTop,
    ScrollToRow {
        row_index: usize,
        align_top: bool,
        leading_context_rows: usize,
    },
}

/// Visual row inside the grouped Command Palette list (either a section header or a selectable item).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteDisplayRow {
    Header { title: String, has_divider: bool },
    Item { filtered_index: usize },
}

/// Builds section-grouped display rows from an already section-ordered `filtered` slice.
#[must_use]
pub fn build_palette_display_rows(filtered: &[&PaletteItem]) -> Vec<PaletteDisplayRow> {
    let mut rows = Vec::with_capacity(filtered.len() + 8);
    let mut last_category: Option<&str> = None;
    for (idx, item) in filtered.iter().enumerate() {
        let cat = item.category.as_str();
        if last_category != Some(cat) {
            rows.push(PaletteDisplayRow::Header {
                title: cat.to_ascii_uppercase(),
                has_divider: last_category.is_some(),
            });
            last_category = Some(cat);
        }
        rows.push(PaletteDisplayRow::Item {
            filtered_index: idx,
        });
    }
    rows
}

/// Maps a filtered item index to its row index in `rows`, or `None` if absent.
#[must_use]
pub fn display_row_for_filtered_index(
    rows: &[PaletteDisplayRow],
    filtered_index: usize,
) -> Option<usize> {
    rows.iter().position(|row| {
        matches!(
            row,
            PaletteDisplayRow::Item {
                filtered_index: idx
            } if *idx == filtered_index
        )
    })
}

/// Maps a display row index back to its filtered item index, returning `None` for
/// section headers or out-of-bounds indices.
#[must_use]
pub fn filtered_index_for_display_row(
    rows: &[PaletteDisplayRow],
    display_row: usize,
) -> Option<usize> {
    match rows.get(display_row) {
        Some(PaletteDisplayRow::Item { filtered_index }) => Some(*filtered_index),
        Some(PaletteDisplayRow::Header { .. }) | None => None,
    }
}

/// Computes the minimal scroll action needed to honor `request` for the current viewport.
#[must_use]
pub fn plan_palette_scroll(
    rows: &[PaletteDisplayRow],
    selected_filtered: Option<usize>,
    request: PaletteRevealRequest,
    scroll_top_px: f32,
    viewport_height_px: f32,
    row_height_px: f32,
) -> PaletteScrollPlan {
    let Some(selected) = selected_filtered else {
        return PaletteScrollPlan::ResetTop;
    };
    if rows.is_empty() || request == PaletteRevealRequest::ResetTop {
        return PaletteScrollPlan::ResetTop;
    }
    let Some(row_idx) = display_row_for_filtered_index(rows, selected) else {
        return PaletteScrollPlan::ResetTop;
    };
    let leading_header = usize::from(
        row_idx > 0
            && matches!(
                rows.get(row_idx - 1),
                Some(PaletteDisplayRow::Header { .. })
            ),
    );
    let row_top = row_idx as f32 * row_height_px;
    let row_bottom = row_top + row_height_px;
    let top_edge = if row_idx == 1 && leading_header == 1 {
        0.0
    } else {
        row_top
    };
    if top_edge >= scroll_top_px - 0.5 && row_bottom <= scroll_top_px + viewport_height_px + 0.5 {
        PaletteScrollPlan::KeepCurrent
    } else if top_edge < scroll_top_px - 0.5 {
        PaletteScrollPlan::ScrollToRow {
            row_index: row_idx,
            align_top: true,
            leading_context_rows: leading_header,
        }
    } else {
        PaletteScrollPlan::ScrollToRow {
            row_index: row_idx,
            align_top: false,
            leading_context_rows: 0,
        }
    }
}

/// One searchable entry displayed in the Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub label: String,
    pub category: String,
    pub shortcut: Option<String>,
    /// Additional searchable terms (e.g. individual setting names inside a
    /// Settings section) matched when the query does not hit `label`/`category`.
    pub keywords: String,
    pub action: PaletteAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedItem {
    item: PaletteItem,
    label_lower: String,
    category_lower: String,
    keywords_lower: String,
    label_is_ascii: bool,
    category_is_ascii: bool,
    keywords_is_ascii: bool,
}

impl IndexedItem {
    fn new(item: PaletteItem) -> Self {
        let label_lower = item.label.to_lowercase();
        let category_lower = item.category.to_lowercase();
        let keywords_lower = item.keywords.to_lowercase();
        let label_is_ascii = label_lower.is_ascii();
        let category_is_ascii = category_lower.is_ascii();
        let keywords_is_ascii = keywords_lower.is_ascii();
        Self {
            item,
            label_lower,
            category_lower,
            keywords_lower,
            label_is_ascii,
            category_is_ascii,
            keywords_is_ascii,
        }
    }
}

/// Pure, headless-testable state for the `Ctrl/Cmd+K` Command Palette.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandPaletteState {
    open: bool,
    query: String,
    items: Vec<IndexedItem>,
    filtered_indices: Vec<usize>,
    selected_index: Option<usize>,
    pending_reveal: Option<PaletteRevealRequest>,
}

struct SelectionSnapshot {
    prev_selected_index: Option<usize>,
    prev_display_row: Option<usize>,
    prev_first_action: Option<PaletteAction>,
    prev_chosen_action: Option<PaletteAction>,
}

impl CommandPaletteState {
    /// Creates a new closed command palette.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the palette with the provided items and resets query & selection.
    pub fn open(&mut self, items: Vec<PaletteItem>) {
        self.open = true;
        self.query.clear();
        self.items = items.into_iter().map(IndexedItem::new).collect();
        self.filtered_indices = (0..self.items.len()).collect();
        self.selected_index = (!self.filtered_indices.is_empty()).then_some(0);
        self.pending_reveal = Some(PaletteRevealRequest::ResetTop);
    }

    /// Closes the palette and resets the query and selection.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.filtered_indices.clear();
        self.selected_index = None;
        self.pending_reveal = None;
    }

    /// Returns `true` while the Command Palette modal is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Returns the active filter query string.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Returns the currently highlighted row index within [`Self::filtered_items`],
    /// defaulting to `0` when no item is selected.
    #[must_use]
    pub const fn selected_index(&self) -> usize {
        match self.selected_index {
            Some(idx) => idx,
            None => 0,
        }
    }

    /// Returns the currently highlighted filtered item index when the palette is open.
    #[must_use]
    pub const fn selected_filtered_index(&self) -> Option<usize> {
        if self.open { self.selected_index } else { None }
    }

    /// Returns the display row index corresponding to the active selection within `rows`.
    #[must_use]
    pub fn selected_display_row(&self, rows: &[PaletteDisplayRow]) -> Option<usize> {
        display_row_for_filtered_index(rows, self.selected_filtered_index()?)
    }

    /// Returns the pending scroll reveal request without consuming it.
    #[must_use]
    pub const fn pending_reveal(&self) -> Option<PaletteRevealRequest> {
        self.pending_reveal
    }

    /// Consumes and returns the pending scroll reveal request, if any.
    pub fn take_pending_reveal(&mut self) -> Option<PaletteRevealRequest> {
        self.pending_reveal.take()
    }

    /// Updates the filter query, recomputes ranked matches, and selects the best one.
    pub fn set_query(&mut self, q: String) {
        self.query = q;
        self.recompute_filtered();
        self.selected_index = (!self.filtered_indices.is_empty()).then_some(0);
        self.pending_reveal = Some(PaletteRevealRequest::ResetTop);
    }

    /// Replaces the workspace files among the items with the ones found for the query, and
    /// highlights the best match, unless the user chose another item.
    pub fn set_files(&mut self, files: impl IntoIterator<Item = String>) {
        let snapshot = self.capture_selection_snapshot();
        self.items
            .retain(|indexed| !matches!(indexed.item.action, PaletteAction::OpenFile(_)));
        self.items.extend(
            files
                .into_iter()
                .map(|path| IndexedItem::new(file_item(path))),
        );
        self.recompute_filtered();
        self.reconcile_selection_after_refresh(snapshot);
    }

    /// Replaces the chat session items while preserving commands, open files, the active
    /// query, and the current selection when still present.
    pub fn set_sessions(&mut self, sessions: &[SessionSummary]) {
        let snapshot = self.capture_selection_snapshot();
        self.items
            .retain(|indexed| !matches!(indexed.item.action, PaletteAction::SwitchSession(_)));
        let insert_at = self
            .items
            .iter()
            .position(|indexed| matches!(indexed.item.action, PaletteAction::OpenFile(_)))
            .unwrap_or(self.items.len());
        let session_items = sessions.iter().map(|session| {
            IndexedItem::new(item(
                session.title.clone(),
                "Chats",
                None,
                session.workspace_root.clone(),
                PaletteAction::SwitchSession(session.session_id.clone()),
            ))
        });
        self.items.splice(insert_at..insert_at, session_items);
        self.recompute_filtered();
        self.reconcile_selection_after_refresh(snapshot);
    }

    fn capture_selection_snapshot(&self) -> SelectionSnapshot {
        let prev_filtered = self.filtered_items();
        let prev_display_rows = build_palette_display_rows(&prev_filtered);
        let prev_selected_index = self.selected_index;
        let prev_display_row = prev_selected_index
            .and_then(|idx| display_row_for_filtered_index(&prev_display_rows, idx));
        let prev_first_action = prev_filtered.first().map(|item| item.action.clone());
        let prev_chosen_action = prev_selected_index
            .filter(|&idx| idx > 0)
            .and_then(|idx| prev_filtered.get(idx))
            .map(|item| item.action.clone());
        SelectionSnapshot {
            prev_selected_index,
            prev_display_row,
            prev_first_action,
            prev_chosen_action,
        }
    }

    fn reconcile_selection_after_refresh(&mut self, snapshot: SelectionSnapshot) {
        if self.filtered_indices.is_empty() {
            self.selected_index = None;
            self.pending_reveal = Some(PaletteRevealRequest::ResetTop);
            return;
        }

        let new_filtered = self.filtered_items();
        let (new_idx, fell_back) = if let Some(ref chosen) = snapshot.prev_chosen_action {
            match new_filtered.iter().position(|item| &item.action == chosen) {
                Some(pos) => (pos, false),
                None => (0, true),
            }
        } else {
            (0, false)
        };
        let new_first_action = new_filtered.first().map(|item| item.action.clone());
        let new_display_row = if snapshot.prev_chosen_action.is_some() && !fell_back {
            let new_display_rows = build_palette_display_rows(&new_filtered);
            display_row_for_filtered_index(&new_display_rows, new_idx)
        } else {
            None
        };
        drop(new_filtered);

        self.selected_index = Some(new_idx);
        if snapshot.prev_selected_index.is_none()
            || (new_idx == 0
                && snapshot.prev_selected_index == Some(0)
                && new_first_action != snapshot.prev_first_action)
        {
            self.pending_reveal = Some(PaletteRevealRequest::ResetTop);
        } else if fell_back
            || (snapshot.prev_chosen_action.is_some()
                && new_display_row != snapshot.prev_display_row)
        {
            self.pending_reveal = Some(PaletteRevealRequest::RevealSelected {
                direction: PaletteNavDirection::Nearest,
            });
        }
    }

    /// Returns the currently matching palette items ordered by relevance score.
    #[must_use]
    pub fn filtered_items(&self) -> Vec<&PaletteItem> {
        self.filtered_indices
            .iter()
            .filter_map(|&idx| self.items.get(idx).map(|indexed| &indexed.item))
            .collect()
    }

    /// Moves the selection highlight up by one row, clamping at `0`, and always
    /// requests reveal when matches exist so tracking resumes after wheel scrolling.
    pub fn move_up(&mut self) {
        self.move_page_up(1);
    }

    /// Moves the selection highlight down by one row, clamping at the last match, and
    /// always requests reveal when matches exist so tracking resumes after wheel scrolling.
    pub fn move_down(&mut self) {
        self.move_page_down(1);
    }

    /// Moves the selection highlight up by `step` rows, clamping at `0`, and requests reveal.
    pub fn move_page_up(&mut self, step: usize) {
        if self.filtered_indices.is_empty() {
            self.selected_index = None;
            self.pending_reveal = None;
            return;
        }
        self.selected_index = Some(self.selected_index.unwrap_or(0).saturating_sub(step));
        self.pending_reveal = Some(PaletteRevealRequest::RevealSelected {
            direction: PaletteNavDirection::Up,
        });
    }

    /// Moves the selection highlight down by `step` rows, clamping at the last match,
    /// and requests reveal.
    pub fn move_page_down(&mut self, step: usize) {
        if self.filtered_indices.is_empty() {
            self.selected_index = None;
            self.pending_reveal = None;
            return;
        }
        let max_idx = self.filtered_indices.len() - 1;
        self.selected_index = Some(
            self.selected_index
                .map_or(0, |idx| idx.saturating_add(step).min(max_idx)),
        );
        self.pending_reveal = Some(PaletteRevealRequest::RevealSelected {
            direction: PaletteNavDirection::Down,
        });
    }

    /// Confirms the highlighted item, closing the palette and returning its
    /// [`PaletteAction`]. Returns `None` without closing if there are no matches
    /// or the palette is closed.
    pub fn confirm(&mut self) -> Option<PaletteAction> {
        if !self.open {
            return None;
        }
        let sel = self.selected_index?;
        let &item_idx = self.filtered_indices.get(sel)?;
        let action = self.items.get(item_idx)?.item.action.clone();
        self.close();
        Some(action)
    }

    fn recompute_filtered(&mut self) {
        let query_lower = self.query.trim().to_lowercase();
        if query_lower.is_empty() {
            self.filtered_indices = (0..self.items.len()).collect();
            self.clamp_selection();
            return;
        }

        let tokens: Vec<QueryToken> = query_lower
            .split_whitespace()
            .map(QueryToken::new)
            .collect();
        if tokens.is_empty() {
            self.filtered_indices = (0..self.items.len()).collect();
            self.clamp_selection();
            return;
        }

        let mut scored: Vec<(i64, usize)> = Vec::new();
        for (idx, indexed) in self.items.iter().enumerate() {
            if let Some(score) = score_item(indexed, &tokens) {
                scored.push((score, idx));
            }
        }

        // Track each category's best score and earliest item index so sections
        // order by best match while keeping items within each section contiguous.
        let mut category_best: std::collections::HashMap<&str, (i64, usize)> =
            std::collections::HashMap::new();
        for &(score, idx) in &scored {
            let cat = self.items[idx].item.category.as_str();
            category_best
                .entry(cat)
                .and_modify(|best| {
                    if score > best.0 || (score == best.0 && idx < best.1) {
                        *best = (score, idx);
                    }
                })
                .or_insert((score, idx));
        }

        scored.sort_unstable_by(|a, b| {
            let cat_a = self.items[a.1].item.category.as_str();
            let cat_b = self.items[b.1].item.category.as_str();
            let (best_a, first_a) = category_best[cat_a];
            let (best_b, first_b) = category_best[cat_b];
            best_b
                .cmp(&best_a)
                .then_with(|| first_a.cmp(&first_b))
                .then_with(|| b.0.cmp(&a.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        self.filtered_indices = scored.into_iter().map(|(_, idx)| idx).collect();
        self.clamp_selection();
    }

    fn clamp_selection(&mut self) {
        if self.filtered_indices.is_empty() {
            self.selected_index = None;
        } else {
            let max_idx = self.filtered_indices.len() - 1;
            self.selected_index = Some(self.selected_index.unwrap_or(0).min(max_idx));
        }
    }
}

struct QueryToken {
    bytes: Vec<u8>,
    chars: Vec<char>,
    is_ascii: bool,
}

impl QueryToken {
    fn new(lower: &str) -> Self {
        let is_ascii = lower.is_ascii();
        Self {
            bytes: lower.as_bytes().to_vec(),
            chars: if is_ascii {
                Vec::new()
            } else {
                lower.chars().collect()
            },
            is_ascii,
        }
    }
}

fn score_item(indexed: &IndexedItem, tokens: &[QueryToken]) -> Option<i64> {
    let mut total_score = 0i64;
    for token in tokens {
        if let Some(s) = score_field(token, &indexed.label_lower, indexed.label_is_ascii) {
            total_score += s;
        } else if let Some(s) =
            score_field(token, &indexed.category_lower, indexed.category_is_ascii)
        {
            total_score += (s / 2) - 40;
        } else if !indexed.keywords_lower.is_empty()
            && let Some(s) = score_field(token, &indexed.keywords_lower, indexed.keywords_is_ascii)
        {
            total_score += (s / 2) - 60;
        } else {
            return None;
        }
    }
    Some(total_score)
}

fn score_field(token: &QueryToken, haystack: &str, haystack_is_ascii: bool) -> Option<i64> {
    if token.is_ascii && haystack_is_ascii {
        score_subsequence_ascii(&token.bytes, haystack.as_bytes())
    } else if token.is_ascii {
        let chars: Vec<char> = token.bytes.iter().map(|&b| b as char).collect();
        score_subsequence_unicode(&chars, haystack)
    } else {
        score_subsequence_unicode(&token.chars, haystack)
    }
}

#[inline]
fn is_ascii_boundary(b: u8) -> bool {
    matches!(b, b' ' | b'/' | b'\\' | b'_' | b'-' | b'.' | b':')
}

fn score_subsequence_ascii(needle: &[u8], haystack: &[u8]) -> Option<i64> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }

    let mut ni = 0usize;
    let mut score = 0i64;
    let mut prev_matched = false;
    let mut consecutive = 0i64;
    let mut first_match = 0usize;
    let mut prev_boundary = true;

    for (hi, &hb) in haystack.iter().enumerate() {
        if hb == needle[ni] {
            if ni == 0 {
                first_match = hi;
                if hi == 0 {
                    score += 80;
                }
            }
            score += 10;
            if prev_boundary {
                score += 25;
            }
            if prev_matched {
                consecutive += 1;
                score += 15 * consecutive;
            } else {
                consecutive = 0;
            }
            prev_matched = true;
            ni += 1;
            if ni == needle.len() {
                let len_penalty = (haystack.len() as i64).min(200);
                let pos_penalty = (first_match as i64).min(100);
                return Some(score - pos_penalty - (len_penalty / 4));
            }
        } else {
            prev_matched = false;
            consecutive = 0;
        }
        prev_boundary = is_ascii_boundary(hb);
    }

    None
}

fn score_subsequence_unicode(needle: &[char], haystack: &str) -> Option<i64> {
    if needle.is_empty() {
        return Some(0);
    }

    let mut ni = 0usize;
    let mut score = 0i64;
    let mut prev_matched = false;
    let mut consecutive = 0i64;
    let mut first_match = 0usize;
    let mut prev_boundary = true;
    let mut char_count = 0usize;

    for (hi, hc) in haystack.chars().enumerate() {
        char_count = hi + 1;
        if ni < needle.len() && hc == needle[ni] {
            if ni == 0 {
                first_match = hi;
                if hi == 0 {
                    score += 80;
                }
            }
            score += 10;
            if prev_boundary {
                score += 25;
            }
            if prev_matched {
                consecutive += 1;
                score += 15 * consecutive;
            } else {
                consecutive = 0;
            }
            prev_matched = true;
            ni += 1;
        } else {
            prev_matched = false;
            consecutive = 0;
        }
        prev_boundary = !hc.is_alphanumeric();
    }

    if ni == needle.len() {
        let len_penalty = (char_count as i64).min(200);
        let pos_penalty = (first_match as i64).min(100);
        Some(score - pos_penalty - (len_penalty / 4))
    } else {
        None
    }
}

fn item(
    label: impl Into<String>,
    category: impl Into<String>,
    shortcut: Option<&str>,
    keywords: impl Into<String>,
    action: PaletteAction,
) -> PaletteItem {
    PaletteItem {
        label: label.into(),
        category: category.into(),
        shortcut: shortcut.map(str::to_string),
        keywords: keywords.into(),
        action,
    }
}

fn file_item(path: String) -> PaletteItem {
    item(
        path.clone(),
        "Files",
        None,
        "",
        PaletteAction::OpenFile(path),
    )
}

/// Builds the default static Command Palette items grouped by section
/// (Session, Panels, Layout, Autonomy Mode, Settings, Chats, Files).
#[must_use]
pub fn build_palette_items(sessions: &[SessionSummary], files: &[String]) -> Vec<PaletteItem> {
    let mut items =
        Vec::with_capacity(19 + SettingsSection::ALL.len() + sessions.len() + files.len());
    items.extend([
        // Session
        item(
            "New Session",
            "Session",
            Some("Ctrl+N"),
            "new thread chat conversation",
            PaletteAction::NewSession,
        ),
        item(
            "Switch Backend / Handoff",
            "Session",
            None,
            "claude codex native provider model",
            PaletteAction::SwitchBackendHandoff,
        ),
        item(
            "Stop Response",
            "Session",
            Some("Esc"),
            "cancel turn interrupt halt",
            PaletteAction::StopTurn,
        ),
        item(
            "Reconnect to Daemon",
            "Session",
            None,
            "connection lost offline restart",
            PaletteAction::ReconnectDaemon,
        ),
        item(
            "Compact Session",
            "Session",
            None,
            "summarize context window tokens",
            PaletteAction::CompactSession,
        ),
        // Panels
        item(
            "Open Side Chat",
            "Panels",
            None,
            "side question right pane",
            PaletteAction::OpenSideChat,
        ),
        item(
            "Open Diffs & Worktrees",
            "Panels",
            None,
            "review changes diff git hunks",
            PaletteAction::OpenDiffs,
        ),
        item(
            "Open Files",
            "Panels",
            None,
            "file explorer tree browse",
            PaletteAction::OpenFiles,
        ),
        item(
            "Open Checkpoints",
            "Panels",
            None,
            "history rewind snapshot restore",
            PaletteAction::OpenCheckpoints,
        ),
        item(
            "Open Terminal",
            "Panels",
            None,
            "shell pty console command line",
            PaletteAction::OpenTerminal,
        ),
        // Plugins
        item(
            "Plugins & Connections",
            "Plugins",
            None,
            "plugins connections github mcp connect disconnect browse",
            PaletteAction::OpenConnections,
        ),
        // Layout
        item(
            "Toggle Left Pane",
            "Layout",
            None,
            "sidebar chats threads workspaces",
            PaletteAction::ToggleLeftPane,
        ),
        item(
            "Toggle Right Pane",
            "Layout",
            None,
            "panel tools inspector",
            PaletteAction::ToggleRightPane,
        ),
        item(
            "Toggle Focus Mode",
            "Layout",
            None,
            "zen hide panes",
            PaletteAction::ToggleFocusMode,
        ),
        // Autonomy Mode
        item(
            "Set Autonomy Mode: Plan",
            "Autonomy Mode",
            None,
            "workspace trust read-only mode",
            PaletteAction::SetAutonomyMode(AutonomyMode::Plan),
        ),
        item(
            "Set Autonomy Mode: Supervised",
            "Autonomy Mode",
            None,
            "workspace trust ask approval mode",
            PaletteAction::SetAutonomyMode(AutonomyMode::Supervised),
        ),
        item(
            "Set Autonomy Mode: Auto Workspace",
            "Autonomy Mode",
            None,
            "workspace trust automatic mode",
            PaletteAction::SetAutonomyMode(AutonomyMode::AutoWorkspace),
        ),
        item(
            "Set Autonomy Mode: YOLO",
            "Autonomy Mode",
            None,
            "workspace trust unrestricted mode",
            PaletteAction::SetAutonomyMode(AutonomyMode::Yolo),
        ),
        // Settings
        item(
            "Open Settings",
            "Settings",
            Some("Ctrl+,"),
            "preferences configuration options",
            PaletteAction::OpenSettings,
        ),
    ]);

    for section in SettingsSection::ALL {
        items.push(item(
            section.label(),
            "Settings",
            None,
            section.keywords(),
            PaletteAction::OpenSettingsSection(section),
        ));
    }
    items.push(item(
        "Raw config.toml",
        "Settings",
        None,
        "raw config toml editor configuration file",
        PaletteAction::OpenRawConfig,
    ));

    // Chats
    for session in sessions {
        items.push(item(
            session.title.clone(),
            "Chats",
            None,
            session.workspace_root.clone(),
            PaletteAction::SwitchSession(session.session_id.clone()),
        ));
    }

    // Files
    items.extend(files.iter().cloned().map(file_item));

    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sample_items() -> Vec<PaletteItem> {
        vec![
            item(
                "New Session",
                "Session",
                Some("Ctrl+N"),
                "",
                PaletteAction::NewSession,
            ),
            item(
                "Open Side Chat",
                "Panel",
                None,
                "",
                PaletteAction::OpenSideChat,
            ),
            item("Open Diffs", "Panel", None, "", PaletteAction::OpenDiffs),
            item(
                "Toggle Focus Mode",
                "View",
                None,
                "",
                PaletteAction::ToggleFocusMode,
            ),
            file_item("crates/zeal-gui/src/state.rs".to_string()),
        ]
    }

    #[test]
    fn palette_fuzzy_ranks_matches_and_handles_empty_results_safely() {
        let mut palette = CommandPaletteState::new();
        assert!(!palette.is_open());

        palette.open(sample_items());
        assert!(palette.is_open());
        assert_eq!(palette.filtered_items().len(), 5);

        palette.set_query("sich".to_string());
        let matches = palette.filtered_items();
        assert!(!matches.is_empty());
        assert_eq!(matches[0].label, "Open Side Chat");

        // Non-matching query yields 0 items and navigation/confirm never panic
        palette.set_query("zzzzzz".to_string());
        assert!(palette.filtered_items().is_empty());
        palette.move_up();
        palette.move_down();
        assert_eq!(palette.selected_index(), 0);
        assert_eq!(palette.confirm(), None);
        assert!(palette.is_open());

        // Restore a valid query and confirm
        palette.set_query("sich".to_string());
        assert_eq!(palette.confirm(), Some(PaletteAction::OpenSideChat));
        assert!(!palette.is_open());
    }

    #[test]
    fn found_files_take_the_highlight_only_until_the_user_moves_it() {
        let mut palette = CommandPaletteState::new();
        palette.open(sample_items());
        palette.set_query("open".to_string());
        assert!(palette.filtered_items().len() > 1);
        palette.set_files(["open".to_string()]);
        assert_eq!(palette.selected_index(), 0);
        assert_eq!(palette.filtered_items()[0].label, "open");

        palette.move_down();
        let chosen = palette.filtered_items()[1].action.clone();
        palette.set_files(["open".to_string(), "open2".to_string()]);
        assert_eq!(palette.confirm(), Some(chosen));
    }

    #[test]
    fn palette_matches_case_insensitively_and_handles_non_ascii_text() {
        let mut palette = CommandPaletteState::new();
        palette.open(vec![
            file_item("docs/Café_Über_Notes.md".to_string()),
            item(
                "日本語セッション",
                "Session",
                None,
                "",
                PaletteAction::SwitchSession("jp-1".to_string()),
            ),
            item(
                "Привет Мир",
                "Session",
                None,
                "",
                PaletteAction::SwitchSession("ru-1".to_string()),
            ),
        ]);

        palette.set_query("CAFÉ üb".to_string());
        let m1 = palette.filtered_items();
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].label, "docs/Café_Über_Notes.md");

        palette.set_query("日本セッ".to_string());
        let m2 = palette.filtered_items();
        assert_eq!(m2.len(), 1);
        assert_eq!(
            m2[0].action,
            PaletteAction::SwitchSession("jp-1".to_string())
        );

        palette.set_query("привет".to_string());
        let m3 = palette.filtered_items();
        assert_eq!(m3.len(), 1);
        assert_eq!(
            m3[0].action,
            PaletteAction::SwitchSession("ru-1".to_string())
        );
    }

    #[test]
    fn palette_clamps_selection_on_query_change_and_rapid_navigation() {
        let mut palette = CommandPaletteState::new();
        palette.open(sample_items());
        for _ in 0..20 {
            palette.move_down();
        }
        assert_eq!(palette.selected_index(), 4);

        // Narrowing query clamps selected_index to the new result count
        palette.set_query("open".to_string());
        let count = palette.filtered_items().len();
        assert_eq!(count, 2);
        assert_eq!(palette.selected_index(), 0, "the best match is selected");

        for _ in 0..20 {
            palette.move_up();
        }
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn found_files_replace_earlier_ones_and_keep_the_selection() {
        let mut palette = CommandPaletteState::new();
        palette.open(sample_items());
        palette.set_query("open".to_string());
        palette.move_down();
        let selected = palette.filtered_items()[1].clone();
        palette.set_files(["src/open_files.rs".to_string()]);
        let items = palette.filtered_items();
        assert!(items.iter().any(|item| item.label == "src/open_files.rs"));
        assert_eq!(items[palette.selected_index()], &selected);

        palette.set_query(String::new());
        palette.set_files(["b.rs".to_string()]);
        let files: Vec<&str> = palette
            .filtered_items()
            .iter()
            .filter(|item| item.category == "Files")
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(files, ["b.rs"]);
    }

    #[test]
    fn palette_handles_20000_items_quickly() {
        let mut items = Vec::with_capacity(20_000);
        for i in 0..19_999 {
            items.push(file_item(format!(
                "crates/module_{}/src/component_{}.rs",
                i / 100,
                i
            )));
        }
        items.push(file_item("crates/zeal-gui/src/palette.rs".to_string()));

        let mut palette = CommandPaletteState::new();
        palette.open(items);

        let started = Instant::now();
        palette.set_query("zealpal".to_string());
        let elapsed = started.elapsed();

        let matches = palette.filtered_items();
        assert!(!matches.is_empty());
        assert_eq!(matches[0].label, "crates/zeal-gui/src/palette.rs");
        assert!(
            elapsed.as_millis() < 500,
            "filtering 20,000 items took {}ms",
            elapsed.as_millis()
        );
    }

    #[test]
    fn palette_searches_all_settings_sections_and_inner_keywords() {
        let mut palette = CommandPaletteState::new();
        palette.open(build_palette_items(&[], &[]));

        // Direct Settings section name match
        palette.set_query("appearance".to_string());
        assert_eq!(
            palette.filtered_items().first().map(|i| &i.action),
            Some(&PaletteAction::OpenSettingsSection(
                SettingsSection::Appearance
            ))
        );

        // Inner setting keyword match ("frosted" -> Appearance)
        palette.set_query("frosted".to_string());
        assert_eq!(
            palette.filtered_items().first().map(|i| &i.action),
            Some(&PaletteAction::OpenSettingsSection(
                SettingsSection::Appearance
            ))
        );

        // Inner setting keyword match ("keychain" -> Models & Keys)
        palette.set_query("keychain".to_string());
        assert_eq!(
            palette.filtered_items().first().map(|i| &i.action),
            Some(&PaletteAction::OpenSettingsSection(SettingsSection::Models))
        );

        // Raw config.toml editor match
        palette.set_query("config.toml".to_string());
        assert_eq!(
            palette.filtered_items().first().map(|i| &i.action),
            Some(&PaletteAction::OpenRawConfig)
        );
    }

    #[test]
    fn palette_groups_items_into_organized_sections_with_dividers() {
        let mut palette = CommandPaletteState::new();
        palette.open(build_palette_items(&[], &["src/main.rs".to_string()]));
        let filtered = palette.filtered_items();
        let rows = build_palette_display_rows(&filtered);
        let headers: Vec<(&str, bool)> = rows
            .iter()
            .filter_map(|r| match r {
                PaletteDisplayRow::Header { title, has_divider } => {
                    Some((title.as_str(), *has_divider))
                }
                PaletteDisplayRow::Item { .. } => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec![
                ("SESSION", false),
                ("PANELS", true),
                ("PLUGINS", true),
                ("LAYOUT", true),
                ("AUTONOMY MODE", true),
                ("SETTINGS", true),
                ("FILES", true),
            ]
        );
    }

    fn large_grouped_items() -> Vec<PaletteItem> {
        let mut items = Vec::with_capacity(60);
        for i in 0..15 {
            items.push(item(
                format!("Chat {i:02}"),
                "Chats",
                None,
                "",
                PaletteAction::SwitchSession(format!("chat-{i}")),
            ));
        }
        for i in 0..15 {
            items.push(item(
                format!("Command {i:02}"),
                "Commands",
                None,
                "",
                PaletteAction::OpenSideChat,
            ));
        }
        for i in 0..15 {
            items.push(item(
                format!("Setting {i:02}"),
                "Settings",
                None,
                "",
                PaletteAction::OpenSettings,
            ));
        }
        for i in 0..15 {
            items.push(file_item(format!("src/file_{i:02}.rs")));
        }
        items
    }

    #[test]
    fn keyboard_navigation_spans_categories_skips_headers_and_plans_minimal_scroll() {
        const ROW_H: f32 = 36.0;
        const VIEWPORT_H: f32 = 360.0; // 10 visible rows

        let mut palette = CommandPaletteState::new();
        palette.open(large_grouped_items());
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::ResetTop)
        );
        assert_eq!(palette.selected_filtered_index(), Some(0));

        let filtered = palette.filtered_items();
        let rows = build_palette_display_rows(&filtered);
        assert_eq!(rows.len(), 64, "60 items + 4 headers (> 3 viewports)");

        // Headers are strictly non-selectable.
        for (row_idx, row) in rows.iter().enumerate() {
            match row {
                PaletteDisplayRow::Header { .. } => {
                    assert_eq!(filtered_index_for_display_row(&rows, row_idx), None);
                }
                PaletteDisplayRow::Item { filtered_index } => {
                    assert_eq!(
                        filtered_index_for_display_row(&rows, row_idx),
                        Some(*filtered_index)
                    );
                    assert_eq!(
                        display_row_for_filtered_index(&rows, *filtered_index),
                        Some(row_idx)
                    );
                }
            }
        }

        // Simulate viewport tracking as user arrows down across every category boundary.
        let mut scroll_top = 0.0_f32;
        for expected_idx in 1..60 {
            palette.move_down();
            assert_eq!(palette.selected_filtered_index(), Some(expected_idx));
            let req = palette.take_pending_reveal().expect("reveal requested");
            let expected_row = display_row_for_filtered_index(&rows, expected_idx).unwrap();
            assert_eq!(palette.selected_display_row(&rows), Some(expected_row));
            let plan = plan_palette_scroll(
                &rows,
                palette.selected_filtered_index(),
                req,
                scroll_top,
                VIEWPORT_H,
                ROW_H,
            );
            match plan {
                PaletteScrollPlan::KeepCurrent => {
                    let row_top = expected_row as f32 * ROW_H;
                    let row_bottom = row_top + ROW_H;
                    assert!(row_top >= scroll_top - 0.5);
                    assert!(row_bottom <= scroll_top + VIEWPORT_H + 0.5);
                }
                PaletteScrollPlan::ScrollToRow {
                    row_index,
                    align_top: false,
                    leading_context_rows: 0,
                } => {
                    assert_eq!(row_index, expected_row);
                    // Minimal scroll: align row bottom to viewport bottom instead of jumping to top.
                    scroll_top = (row_index + 1) as f32 * ROW_H - VIEWPORT_H;
                }
                other => panic!("unexpected plan moving down to {expected_idx}: {other:?}"),
            }
        }
        assert!(scroll_top > VIEWPORT_H * 3.0);

        // Arrow back up across every category boundary; leading header is revealed.
        for expected_idx in (0..59).rev() {
            palette.move_up();
            assert_eq!(palette.selected_filtered_index(), Some(expected_idx));
            let req = palette.take_pending_reveal().expect("reveal requested");
            let expected_row = display_row_for_filtered_index(&rows, expected_idx).unwrap();
            let is_first_in_cat = matches!(
                rows.get(expected_row - 1),
                Some(PaletteDisplayRow::Header { .. })
            );
            let plan = plan_palette_scroll(
                &rows,
                palette.selected_filtered_index(),
                req,
                scroll_top,
                VIEWPORT_H,
                ROW_H,
            );
            match plan {
                PaletteScrollPlan::KeepCurrent => {}
                PaletteScrollPlan::ScrollToRow {
                    row_index,
                    align_top: true,
                    leading_context_rows,
                } => {
                    assert_eq!(row_index, expected_row);
                    assert_eq!(leading_context_rows, usize::from(is_first_in_cat));
                    scroll_top = row_index.saturating_sub(leading_context_rows) as f32 * ROW_H;
                }
                other => panic!("unexpected plan moving up to {expected_idx}: {other:?}"),
            }
        }
        assert_eq!(scroll_top, 0.0);
    }

    #[test]
    fn wheel_scroll_away_then_arrow_resumes_tracking_including_at_bounds() {
        const ROW_H: f32 = 36.0;
        const VIEWPORT_H: f32 = 360.0;

        let mut palette = CommandPaletteState::new();
        palette.open(large_grouped_items());
        let _ = palette.take_pending_reveal();
        let filtered = palette.filtered_items();
        let rows = build_palette_display_rows(&filtered);

        // Clamped at 0 after user manually scrolls far down: Arrow Up still requests reveal.
        palette.move_up();
        assert_eq!(palette.selected_filtered_index(), Some(0));
        let req = palette
            .take_pending_reveal()
            .expect("clamped move_up must still request reveal");
        assert_eq!(
            plan_palette_scroll(
                &rows,
                palette.selected_filtered_index(),
                req,
                1200.0,
                VIEWPORT_H,
                ROW_H
            ),
            PaletteScrollPlan::ScrollToRow {
                row_index: 1,
                align_top: true,
                leading_context_rows: 1,
            }
        );

        // Partially scrolled past header 0 (row 0 half hidden): reveals row 0 too.
        assert_eq!(
            plan_palette_scroll(&rows, Some(0), req, 18.0, VIEWPORT_H, ROW_H),
            PaletteScrollPlan::ScrollToRow {
                row_index: 1,
                align_top: true,
                leading_context_rows: 1,
            }
        );

        // Clamped at last item (59) after user manually scrolls back to top: Arrow Down reveals bottom.
        palette.move_page_down(100);
        assert_eq!(palette.selected_filtered_index(), Some(59));
        let _ = palette.take_pending_reveal();
        palette.move_down();
        assert_eq!(palette.selected_filtered_index(), Some(59));
        let req = palette
            .take_pending_reveal()
            .expect("clamped move_down must still request reveal");
        assert_eq!(
            plan_palette_scroll(
                &rows,
                palette.selected_filtered_index(),
                req,
                0.0,
                VIEWPORT_H,
                ROW_H
            ),
            PaletteScrollPlan::ScrollToRow {
                row_index: 63,
                align_top: false,
                leading_context_rows: 0,
            }
        );
    }

    #[test]
    fn filtering_empty_clear_reopen_and_confirm_behavior() {
        let mut palette = CommandPaletteState::new();
        palette.open(large_grouped_items());
        palette.move_page_down(25);
        assert_eq!(palette.selected_filtered_index(), Some(25));
        let _ = palette.take_pending_reveal();

        // Filter 60 items down to 1 exact match: resets to top.
        palette.set_query("file_14".to_string());
        assert_eq!(palette.filtered_items().len(), 1);
        assert_eq!(palette.selected_filtered_index(), Some(0));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::ResetTop)
        );

        // Zero results clear stale selection and prevent confirm from closing.
        palette.set_query("no_such_item_xyz".to_string());
        assert!(palette.filtered_items().is_empty());
        assert_eq!(palette.selected_filtered_index(), None);
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::ResetTop)
        );
        assert_eq!(palette.confirm(), None);
        assert!(palette.is_open());
        palette.move_up();
        palette.move_down();
        assert_eq!(palette.pending_reveal(), None);

        // Clearing query restores valid visible selection at top.
        palette.set_query(String::new());
        assert_eq!(palette.filtered_items().len(), 60);
        assert_eq!(palette.selected_filtered_index(), Some(0));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::ResetTop)
        );

        // Filter to a single file and confirm executes exact visible match.
        palette.set_query("file_07".to_string());
        assert_eq!(
            palette.confirm(),
            Some(PaletteAction::OpenFile("src/file_07.rs".to_string()))
        );
        assert!(!palette.is_open());
        assert_eq!(palette.selected_filtered_index(), None);
        assert_eq!(palette.pending_reveal(), None);

        // Reopening resets query, selection, and requests ResetTop.
        palette.open(large_grouped_items());
        assert!(palette.query().is_empty());
        assert_eq!(palette.selected_filtered_index(), Some(0));
        assert_eq!(
            palette.pending_reveal(),
            Some(PaletteRevealRequest::ResetTop)
        );
    }

    #[test]
    fn unchanged_background_refresh_does_not_overwrite_scroll_state() {
        let session = |id: &str, title: &str| SessionSummary {
            account: None,
            session_id: id.to_string(),
            title: title.to_string(),
            workspace_root: "/repo".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: zeal_protocol::BackendKind::Native,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            pinned: false,
            archived: false,
            last_message_at: 0,
            created_at: 0,
            activity: zeal_protocol::SessionActivity::default(),
        };

        let mut palette = CommandPaletteState::new();
        palette.open(build_palette_items(
            &[session("s1", "First chat"), session("s2", "Second chat")],
            &["src/a.rs".to_string()],
        ));
        palette.move_down();
        palette.move_down();
        let chosen = palette.filtered_items()[2].action.clone();
        let _ = palette.take_pending_reveal();

        // Adding a file below the selection does not move its display row -> no reveal!
        palette.set_files(["src/a.rs".to_string(), "src/b.rs".to_string()]);
        assert_eq!(palette.selected_filtered_index(), Some(2));
        assert_eq!(palette.filtered_items()[2].action, chosen);
        assert_eq!(palette.pending_reveal(), None);

        // Adding a session keeps non-session items before Chats at the same display row -> no reveal.
        palette.set_sessions(&[
            session("s1", "First chat"),
            session("s2", "Second chat"),
            session("s3", "Third chat"),
        ]);
        assert_eq!(palette.selected_filtered_index(), Some(2));
        assert_eq!(palette.pending_reveal(), None);

        // Now select a file so shifting Chats above it changes its display row -> Nearest reveal.
        palette.move_page_down(100);
        let file_action = palette.filtered_items()[palette.selected_index()]
            .action
            .clone();
        assert_eq!(file_action, PaletteAction::OpenFile("src/b.rs".to_string()));
        let _ = palette.take_pending_reveal();

        palette.set_sessions(&[
            session("s1", "First chat"),
            session("s2", "Second chat"),
            session("s3", "Third chat"),
            session("s4", "Fourth chat"),
        ]);
        assert_eq!(
            palette.filtered_items()[palette.selected_index()].action,
            file_action
        );
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::RevealSelected {
                direction: PaletteNavDirection::Nearest
            })
        );

        // Removing the selected file falls back to index 0 with Nearest reveal.
        palette.set_files(["src/only.rs".to_string()]);
        assert_eq!(palette.selected_filtered_index(), Some(0));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::RevealSelected {
                direction: PaletteNavDirection::Nearest
            })
        );

        // Refreshing when index 0 is selected and index 0 changes triggers ResetTop.
        palette.set_query("only".to_string());
        let _ = palette.take_pending_reveal();
        palette.set_files(["src/only_best.rs".to_string()]);
        assert_eq!(palette.selected_filtered_index(), Some(0));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::ResetTop)
        );
    }

    #[test]
    fn page_up_and_page_down_clamp_and_request_reveal() {
        let mut palette = CommandPaletteState::new();
        palette.open(large_grouped_items());
        let _ = palette.take_pending_reveal();

        palette.move_page_down(10);
        assert_eq!(palette.selected_filtered_index(), Some(10));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::RevealSelected {
                direction: PaletteNavDirection::Down
            })
        );

        palette.move_page_down(999);
        assert_eq!(palette.selected_filtered_index(), Some(59));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::RevealSelected {
                direction: PaletteNavDirection::Down
            })
        );

        palette.move_page_up(15);
        assert_eq!(palette.selected_filtered_index(), Some(44));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::RevealSelected {
                direction: PaletteNavDirection::Up
            })
        );

        palette.move_page_up(999);
        assert_eq!(palette.selected_filtered_index(), Some(0));
        assert_eq!(
            palette.take_pending_reveal(),
            Some(PaletteRevealRequest::RevealSelected {
                direction: PaletteNavDirection::Up
            })
        );
    }
}
