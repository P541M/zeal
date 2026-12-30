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
    selected_index: usize,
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
        self.selected_index = 0;
    }

    /// Closes the palette and resets the query and selection.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.filtered_indices.clear();
        self.selected_index = 0;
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

    /// Returns the currently highlighted row index within [`Self::filtered_items`].
    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// Updates the filter query, recomputes ranked matches, and selects the best one.
    pub fn set_query(&mut self, q: String) {
        self.query = q;
        self.selected_index = 0;
        self.recompute_filtered();
    }

    /// Replaces the workspace files among the items with the ones found for the query, and
    /// highlights the best match, unless the user chose another item.
    pub fn set_files(&mut self, files: impl IntoIterator<Item = String>) {
        let selected = self
            .filtered_indices
            .get(self.selected_index)
            .filter(|_| self.selected_index > 0)
            .and_then(|&idx| self.items.get(idx))
            .map(|indexed| indexed.item.action.clone());
        self.items
            .retain(|indexed| !matches!(indexed.item.action, PaletteAction::OpenFile(_)));
        self.items.extend(
            files
                .into_iter()
                .map(|path| IndexedItem::new(file_item(path))),
        );
        self.recompute_filtered();
        self.selected_index = self
            .filtered_items()
            .iter()
            .position(|item| Some(&item.action) == selected.as_ref())
            .unwrap_or(0);
    }

    /// Replaces the chat session items while preserving commands, open files, the active
    /// query, and the current selection when still present.
    pub fn set_sessions(&mut self, sessions: &[SessionSummary]) {
        let selected = self
            .filtered_indices
            .get(self.selected_index)
            .filter(|_| self.selected_index > 0)
            .and_then(|&idx| self.items.get(idx))
            .map(|indexed| indexed.item.action.clone());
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
        self.selected_index = self
            .filtered_items()
            .iter()
            .position(|item| Some(&item.action) == selected.as_ref())
            .unwrap_or(0);
    }

    /// Returns the currently matching palette items ordered by relevance score.
    #[must_use]
    pub fn filtered_items(&self) -> Vec<&PaletteItem> {
        self.filtered_indices
            .iter()
            .filter_map(|&idx| self.items.get(idx).map(|indexed| &indexed.item))
            .collect()
    }

    /// Moves the selection highlight up by one row, clamping at `0`.
    pub fn move_up(&mut self) {
        if self.filtered_indices.is_empty() {
            self.selected_index = 0;
        } else {
            self.selected_index = self.selected_index.saturating_sub(1);
        }
    }

    /// Moves the selection highlight down by one row, clamping at the last match.
    pub fn move_down(&mut self) {
        if self.filtered_indices.is_empty() {
            self.selected_index = 0;
        } else {
            self.selected_index = (self.selected_index + 1).min(self.filtered_indices.len() - 1);
        }
    }

    /// Confirms the highlighted item, closing the palette and returning its
    /// [`PaletteAction`]. Returns `None` without closing if there are no matches
    /// or the palette is closed.
    pub fn confirm(&mut self) -> Option<PaletteAction> {
        if !self.open || self.filtered_indices.is_empty() {
            return None;
        }
        let item_idx = *self.filtered_indices.get(self.selected_index)?;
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
            self.selected_index = 0;
        } else {
            self.selected_index = self.selected_index.min(self.filtered_indices.len() - 1);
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
}
