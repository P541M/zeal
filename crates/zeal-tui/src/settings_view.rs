//! Settings modal (`Ctrl+,`, `/settings`, `/profile`): activity profile, skills,
//! configuration, and local storage.
//!
//! The daemon does all of the work. This module only shows its answers and builds commands.

use crate::keys::{Preset, TuiShortcutAction, TuiShortcuts};
use crate::theme::{Theme, ThemePreset};
use crate::trust_view::escape_untrusted;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::cell::Cell;
use std::fmt;
use std::path::Path;
use zeal_core::config::{
    BrowserViewport, LinkTarget, SearchProvider, ZealConfig, reset_tui_defaults_toml,
    set_tui_theme_toml,
};
use zeal_core::{ProviderId, ProviderRow, disable_notes, provider_rows, set_provider_enabled_toml};
use zeal_protocol::BackendAvailability;
use zeal_protocol::{
    ApiKeySource, BackendKind, ClientCommand, DiskUsageReport, ExtensionScope, KeptWorktree,
    LlmProviderKind, NamedCount, ProfileStats, ProviderHealthEntry, ProviderKeyStatus,
    PullDiscoveryPolicy, RepoPullDiscovery, SandboxMode, SandboxSupport, SecretText, SkillInfo,
    SkillState, UsageRow, WorktreeLocation, redact_secrets,
};

/// Heatmap glyphs from no activity to the most.
const SHADES: [&str; 5] = ["·", "░", "▒", "▓", "█"];
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
/// Ranges of the profile in days. 0 is all time.
const RANGES: [u32; 4] = [90, 30, 7, 0];
/// Most rows shown per ranking.
const TOP_ROWS: usize = 5;
const PAGE: usize = 10;

/// Tab of the settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Profile,
    Skills,
    Config,
    Storage,
}

impl SettingsTab {
    const ALL: [Self; 4] = [Self::Profile, Self::Skills, Self::Config, Self::Storage];

    const fn label(self) -> &'static str {
        match self {
            Self::Profile => "Profile",
            Self::Skills => "Skills",
            Self::Config => "Config",
            Self::Storage => "Storage",
        }
    }

    fn step(self, by: usize) -> Self {
        let index = Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0);
        Self::ALL[(index + by) % Self::ALL.len()]
    }
}

/// A value that never appears in `Debug` output.
#[derive(Default)]
struct Hidden<T>(T);

impl<T> fmt::Debug for Hidden<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

/// The settings file as the daemon last reported it.
#[derive(Debug)]
struct Config {
    available_backends: Vec<BackendAvailability>,
    text: SecretText,
    sha256: String,
    provider_keys: Vec<ProviderKeyStatus>,
    restart_required: Vec<String>,
    /// Why the text is not in effect.
    problem: Option<String>,
    sandbox_support: Option<SandboxSupport>,
}

#[derive(Debug)]
struct EditLine {
    text: Hidden<String>,
    /// The line ends with CR LF.
    cr: bool,
}

/// Editor for the settings text.
#[derive(Debug)]
struct Editor {
    lines: Vec<EditLine>,
    row: usize,
    /// Position in characters.
    col: usize,
    /// Hash of the text that was opened, so that the daemon can refuse a lost update.
    base_sha256: String,
    /// Texts that were sent to be saved and are not the opened text yet.
    sent: Vec<Hidden<String>>,
    changed: bool,
    /// The file changed since it was opened.
    outdated: bool,
    /// Escape was pressed once on changed text.
    discard: bool,
    scroll: Cell<usize>,
}

impl Editor {
    fn new(config: &Config) -> Self {
        let lines = config
            .text
            .expose()
            .split('\n')
            .map(|line| {
                let text = line.strip_suffix('\r');
                EditLine {
                    text: Hidden(text.unwrap_or(line).to_string()),
                    cr: text.is_some(),
                }
            })
            .collect();
        Self {
            lines,
            row: 0,
            col: 0,
            base_sha256: config.sha256.clone(),
            sent: Vec::new(),
            changed: false,
            outdated: false,
            discard: false,
            scroll: Cell::new(0),
        }
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            text.push_str(&line.text.0);
            if line.cr {
                text.push('\r');
            }
        }
        text
    }

    fn line_len(&self) -> usize {
        self.lines[self.row].text.0.chars().count()
    }

    /// Byte position of the cursor in its line.
    fn offset(&self) -> usize {
        let line = &self.lines[self.row].text.0;
        line.char_indices()
            .nth(self.col)
            .map_or(line.len(), |(index, _)| index)
    }

    fn insert(&mut self, c: char) {
        let at = self.offset();
        self.lines[self.row].text.0.insert(at, c);
        self.col += 1;
        self.changed = true;
    }

    fn split_line(&mut self) {
        let at = self.offset();
        let line = &mut self.lines[self.row];
        // The last line has no line end, so it takes the one that the file uses.
        let rest = line.text.0.split_off(at);
        let cr = line.cr;
        let uses_cr = self.lines.first().is_some_and(|first| first.cr);
        self.lines[self.row].cr = cr || uses_cr;
        self.row += 1;
        self.lines.insert(
            self.row,
            EditLine {
                text: Hidden(rest),
                cr,
            },
        );
        self.col = 0;
        self.changed = true;
    }

    /// Joins the line after `row` to it.
    fn join(&mut self, row: usize) {
        let next = self.lines.remove(row + 1);
        self.lines[row].text.0.push_str(&next.text.0);
        self.lines[row].cr = next.cr;
        self.changed = true;
    }

    fn backspace(&mut self) {
        if self.col > 0 {
            self.col -= 1;
            self.delete();
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.line_len();
            self.join(self.row);
        }
    }

    fn delete(&mut self) {
        if self.col < self.line_len() {
            let at = self.offset();
            self.lines[self.row].text.0.remove(at);
            self.changed = true;
        } else if self.row + 1 < self.lines.len() {
            self.join(self.row);
        }
    }

    fn move_rows(&mut self, by: isize) {
        self.row = self.row.saturating_add_signed(by).min(self.lines.len() - 1);
        self.col = self.col.min(self.line_len());
    }

    fn move_left(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.line_len();
        }
    }

    fn move_right(&mut self) {
        if self.col < self.line_len() {
            self.col += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if std::mem::take(&mut self.discard) {
            // This key only answered the question.
            return;
        }
        match key.code {
            KeyCode::Up => self.move_rows(-1),
            KeyCode::Down => self.move_rows(1),
            KeyCode::PageUp => self.move_rows(-(PAGE as isize)),
            KeyCode::PageDown => self.move_rows(PAGE as isize),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home => self.col = 0,
            KeyCode::End => self.col = self.line_len(),
            KeyCode::Enter => self.split_line(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Tab => self.insert('\t'),
            KeyCode::Char(c) if is_text(key.modifiers) => self.insert(c),
            _ => {}
        }
    }

    /// Renders the lines around the cursor and returns the cursor position in `area`.
    fn render(&self, frame: &mut Frame, area: Rect) {
        let height = usize::from(area.height).max(1);
        let width = usize::from(area.width).max(1);
        let scroll = self
            .scroll
            .get()
            .clamp((self.row + 1).saturating_sub(height), self.row);
        self.scroll.set(scroll);

        let before: String = self.lines[self.row].text.0.chars().take(self.col).collect();
        let cursor = columns(&escape_untrusted(&before));
        // The whole view moves sideways, so that columns stay aligned.
        let left = (cursor + 1).saturating_sub(width);
        let lines: Vec<Line<'_>> = self
            .lines
            .iter()
            .enumerate()
            .skip(scroll)
            .take(height)
            .map(|(row, line)| {
                // A secret stays hidden until the user goes to its line.
                let text = if row == self.row {
                    line.text.0.clone()
                } else {
                    redact_secrets(&line.text.0)
                };
                Line::from(cut(&escape_untrusted(&text), left, width))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), area);
        let offset = |value: usize| u16::try_from(value).unwrap_or(u16::MAX);
        frame.set_cursor_position((
            area.x.saturating_add(offset(cursor - left)),
            area.y.saturating_add(offset(self.row - scroll)),
        ));
    }
}

/// An API key that is being typed. It is shown as dots only.
#[derive(Debug)]
struct KeyEntry {
    provider: LlmProviderKind,
    value: Hidden<String>,
}

/// What a pressed `y` confirms.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Confirm {
    DisableProvider(ProviderId),
    CleanUp,
    DeleteKey(LlmProviderKind),
    ResetTuiDefaults,
}

/// What the modal needs to know about the attached session.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SettingsContext<'a> {
    pub session_id: Option<&'a str>,
    pub workspace_root: Option<&'a str>,
    /// The last health list, for the CLIs' sign-in states.
    pub provider_health: &'a [ProviderHealthEntry],
}

/// Where worktrees of the workspace go, and its stored discovery choice.
#[derive(Debug)]
struct GitPreferences {
    worktrees: WorktreeLocation,
    origin: Option<(String, String)>,
    repos: Vec<RepoPullDiscovery>,
}

/// State of the settings modal.
#[derive(Debug, Default)]
pub struct SettingsModalState {
    tab: SettingsTab,
    range: usize,
    stats: Option<ProfileStats>,
    skills: Option<Vec<SkillInfo>>,
    skill_cursor: usize,
    /// Extension lists that were asked for here, and not by a slash command.
    expected_lists: usize,
    /// Extension lists of an earlier session that are still on their way.
    stale_lists: usize,
    config: Option<Config>,
    /// The last thing the daemon said about new versions.
    update_result: Option<String>,
    editor: Option<Editor>,
    key_entry: Option<KeyEntry>,
    confirm: Option<Confirm>,
    /// The Config tab shows the provider switches instead of its overview.
    providers_open: bool,
    provider_cursor: usize,
    storage: Option<DiskUsageReport>,
    git: Option<GitPreferences>,
    cleaned: Option<(u32, Vec<KeptWorktree>)>,
    /// Result of the last action, or why it was refused.
    message: Option<String>,
    scroll: usize,
    max_scroll: Cell<usize>,
}

impl SettingsModalState {
    /// Opens `tab` and returns the commands that load it.
    pub(crate) fn open(
        &mut self,
        tab: SettingsTab,
        context: SettingsContext<'_>,
    ) -> Vec<ClientCommand> {
        self.close();
        self.tab = tab;
        self.scroll = 0;
        self.load(context)
    }

    /// Forgets what was being typed. Called whenever the modal goes away.
    pub(crate) fn close(&mut self) {
        self.editor = None;
        self.key_entry = None;
        self.confirm = None;
        self.message = None;
    }

    /// `true` while the modal is reading typed text (an API key or an open editor).
    pub(crate) fn takes_text(&self) -> bool {
        self.key_entry.is_some() || self.editor.is_some()
    }

    /// Whether the open tab uses the letter of `key` itself.
    pub(crate) fn uses_key(&self, key: KeyEvent) -> bool {
        self.tab == SettingsTab::Config
            && is_text(key.modifiers)
            && matches!(key.code, KeyCode::Char('g' | 'G'))
    }

    /// Goes to the first or the last row of the open tab.
    pub(crate) fn move_to_end(&mut self, last: bool) {
        self.move_rows(if last { isize::MAX } else { isize::MIN });
    }

    /// Drops what belongs to the workspace of the previous session.
    pub(crate) fn reset_for_session(&mut self) {
        self.skills = None;
        self.stale_lists += std::mem::take(&mut self.expected_lists);
        self.storage = None;
        self.git = None;
        self.cleaned = None;
    }

    /// Counts a list that a slash command asked for in the previous session.
    pub(crate) fn expect_stale_list(&mut self) {
        self.stale_lists += 1;
    }

    /// `true` if the extension list that just arrived belongs to an earlier session.
    /// Answers arrive in the order of the requests.
    pub(crate) fn drop_stale_list(&mut self) -> bool {
        let is_stale = self.stale_lists > 0;
        self.stale_lists = self.stale_lists.saturating_sub(1);
        is_stale
    }

    fn load(&mut self, context: SettingsContext<'_>) -> Vec<ClientCommand> {
        match self.tab {
            SettingsTab::Profile => vec![ClientCommand::GetProfileStats {
                days: RANGES[self.range],
            }],
            SettingsTab::Skills => self.load_skills(context).into_iter().collect(),
            SettingsTab::Config => vec![ClientCommand::GetSettings],
            SettingsTab::Storage => context.workspace_root.map_or_else(Vec::new, |root| {
                vec![
                    ClientCommand::GetDiskUsage {
                        workspace_root: root.to_string(),
                    },
                    ClientCommand::GetGitPreferences {
                        workspace_root: root.to_string(),
                    },
                ]
            }),
        }
    }

    fn load_skills(&mut self, context: SettingsContext<'_>) -> Option<ClientCommand> {
        let session_id = context.session_id?.to_string();
        self.expected_lists += 1;
        Some(ClientCommand::ListExtensions { session_id })
    }

    /// Handles a key while the modal is open. `None` closes it.
    pub(crate) fn handle_key(
        &mut self,
        key: KeyEvent,
        context: SettingsContext<'_>,
    ) -> Option<Vec<ClientCommand>> {
        if self.key_entry.is_some() {
            return Some(self.handle_key_entry(key).into_iter().collect());
        }
        if self.editor.is_some() {
            return Some(self.handle_editor(key).into_iter().collect());
        }
        if let Some(confirm) = self.confirm.take() {
            if !matches!(key.code, KeyCode::Char('y' | 'Y')) {
                return Some(Vec::new());
            }
            return Some(match (confirm, context.workspace_root) {
                (Confirm::DisableProvider(provider), _) => {
                    self.set_provider(&provider, false).into_iter().collect()
                }
                (Confirm::DeleteKey(provider), _) => {
                    vec![ClientCommand::DeleteProviderApiKey { provider }]
                }
                (Confirm::CleanUp, Some(root)) => vec![
                    ClientCommand::CleanupOrphanWorktrees {
                        workspace_root: root.to_string(),
                    },
                    ClientCommand::GetDiskUsage {
                        workspace_root: root.to_string(),
                    },
                ],
                (Confirm::CleanUp, None) => Vec::new(),
                (Confirm::ResetTuiDefaults, _) => self.reset_tui_defaults().into_iter().collect(),
            });
        }

        if self.tab == SettingsTab::Config
            && self.providers_open
            && matches!(key.code, KeyCode::Esc | KeyCode::Char('p'))
        {
            self.providers_open = false;
            self.scroll = 0;
            return Some(Vec::new());
        }

        let mut commands = Vec::new();
        match key.code {
            KeyCode::Esc => return None,
            KeyCode::Tab | KeyCode::Right => commands = self.switch(self.tab.step(1), context),
            KeyCode::BackTab | KeyCode::Left => {
                commands = self.switch(self.tab.step(SettingsTab::ALL.len() - 1), context);
            }
            KeyCode::Up => self.move_rows(-1),
            KeyCode::Down => self.move_rows(1),
            KeyCode::PageUp => self.move_rows(-(PAGE as isize)),
            KeyCode::PageDown => self.move_rows(PAGE as isize),
            KeyCode::Char('r') if is_text(key.modifiers) => {
                self.message = None;
                commands = self.load(context);
            }
            KeyCode::Char(c) if is_text(key.modifiers) => {
                self.message = None;
                match self.tab {
                    SettingsTab::Profile if c == 'd' => {
                        self.range = (self.range + 1) % RANGES.len();
                        commands = self.load(context);
                    }
                    SettingsTab::Skills if c == ' ' => {
                        commands = self.toggle_skill(context);
                    }
                    SettingsTab::Config => {
                        commands = self.config_key(c).into_iter().collect();
                    }
                    SettingsTab::Storage if c == 'c' && context.workspace_root.is_some() => {
                        self.confirm = Some(Confirm::CleanUp);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Some(commands)
    }

    fn switch(&mut self, tab: SettingsTab, context: SettingsContext<'_>) -> Vec<ClientCommand> {
        self.tab = tab;
        self.scroll = 0;
        self.providers_open = false;
        self.message = None;
        self.load(context)
    }

    fn move_rows(&mut self, by: isize) {
        if self.tab == SettingsTab::Config && self.providers_open {
            let last = self.provider_rows(&[]).len().saturating_sub(1);
            self.provider_cursor = self.provider_cursor.saturating_add_signed(by).min(last);
        } else if self.tab == SettingsTab::Skills {
            let last = self.skills.as_ref().map_or(0, Vec::len).saturating_sub(1);
            self.skill_cursor = self.skill_cursor.saturating_add_signed(by).min(last);
        } else {
            self.scroll = self
                .scroll
                .saturating_add_signed(by)
                .min(self.max_scroll.get());
        }
    }

    fn toggle_skill(&mut self, context: SettingsContext<'_>) -> Vec<ClientCommand> {
        let selected = self
            .skills
            .as_ref()
            .and_then(|skills| skills.get(self.skill_cursor));
        let Some(skill) = selected else {
            return Vec::new();
        };
        let enabled = match skill.state {
            SkillState::Active => false,
            SkillState::Disabled => true,
            SkillState::Shadowed | SkillState::Untrusted | SkillState::Invalid => {
                self.message =
                    Some("Only an active or a disabled skill can be switched.".to_string());
                return Vec::new();
            }
        };
        let mut commands = vec![ClientCommand::ToggleSkill {
            skill_id: skill.name.clone(),
            enabled,
            workspace_root: context.workspace_root.map(str::to_string),
        }];
        commands.extend(self.load_skills(context));
        commands
    }

    /// The switches, while the file that holds them is in effect.
    fn provider_rows(&self, health: &[ProviderHealthEntry]) -> Vec<ProviderRow> {
        let Some(config) = self.config.as_ref().filter(|c| c.problem.is_none()) else {
            return Vec::new();
        };
        ZealConfig::parse(Path::new("config.toml"), config.text.expose())
            .map(|parsed| {
                provider_rows(
                    &config.available_backends,
                    &config.provider_keys,
                    &parsed,
                    health,
                )
            })
            .unwrap_or_default()
    }

    /// Turning a provider on saves at once. Turning it off asks first.
    fn toggle_provider(&mut self) -> Option<ClientCommand> {
        let row = self
            .provider_rows(&[])
            .into_iter()
            .nth(self.provider_cursor)?;
        if row.enabled {
            self.confirm = Some(Confirm::DisableProvider(row.id));
            return None;
        }
        self.set_provider(&row.id, true)
    }

    fn set_provider(&mut self, id: &ProviderId, enabled: bool) -> Option<ClientCommand> {
        let config = self.config.as_ref()?;
        match set_provider_enabled_toml(config.text.expose(), id, enabled) {
            Ok(updated) => Some(ClientCommand::UpdateSettings {
                raw_toml: SecretText::new(updated),
                expected_sha256: Some(config.sha256.clone()),
            }),
            Err(message) => {
                self.message = Some(message);
                None
            }
        }
    }

    fn config_key(&mut self, c: char) -> Option<ClientCommand> {
        let provider = match c {
            'a' => LlmProviderKind::Anthropic,
            'o' => LlmProviderKind::OpenAi,
            'g' => LlmProviderKind::Gemini,
            'A' => {
                self.confirm = Some(Confirm::DeleteKey(LlmProviderKind::Anthropic));
                return None;
            }
            'O' => {
                self.confirm = Some(Confirm::DeleteKey(LlmProviderKind::OpenAi));
                return None;
            }
            'G' => {
                self.confirm = Some(Confirm::DeleteKey(LlmProviderKind::Gemini));
                return None;
            }
            'e' => {
                self.editor = self.config.as_ref().map(Editor::new);
                return None;
            }
            't' => return self.cycle_tui_theme(),
            ' ' if self.providers_open => return self.toggle_provider(),
            'p' => {
                self.providers_open = true;
                self.provider_cursor = 0;
                self.scroll = 0;
                // The TUI's refresh of the sign-in states.
                return Some(ClientCommand::CheckProviderHealth);
            }
            'R' => {
                self.confirm = Some(Confirm::ResetTuiDefaults);
                return None;
            }
            _ => return None,
        };
        self.key_entry = Some(KeyEntry {
            provider,
            value: Hidden::default(),
        });
        None
    }

    fn cycle_tui_theme(&mut self) -> Option<ClientCommand> {
        let config = self.config.as_ref()?;
        if config.problem.is_some() {
            self.message = Some("Fix config.toml errors before changing TUI theme.".to_string());
            return None;
        }
        let current = ZealConfig::parse(Path::new("config.toml"), config.text.expose())
            .map_or(ThemePreset::Default, |cfg| {
                ThemePreset::from_name(&cfg.tui.theme)
            });
        let next = current.next();
        match set_tui_theme_toml(config.text.expose(), next.as_str()) {
            Ok(updated) => Some(ClientCommand::UpdateSettings {
                raw_toml: SecretText::new(updated),
                expected_sha256: Some(config.sha256.clone()),
            }),
            Err(err) => {
                self.message = Some(err);
                None
            }
        }
    }

    fn reset_tui_defaults(&mut self) -> Option<ClientCommand> {
        let config = self.config.as_ref()?;
        if config.problem.is_some() {
            self.message =
                Some("Fix config.toml errors before resetting TUI defaults.".to_string());
            return None;
        }
        match reset_tui_defaults_toml(config.text.expose()) {
            Ok(updated) => Some(ClientCommand::UpdateSettings {
                raw_toml: SecretText::new(updated),
                expected_sha256: Some(config.sha256.clone()),
            }),
            Err(err) => {
                self.message = Some(err);
                None
            }
        }
    }

    fn handle_key_entry(&mut self, key: KeyEvent) -> Option<ClientCommand> {
        let entry = self.key_entry.as_mut()?;
        match key.code {
            KeyCode::Esc => self.key_entry = None,
            KeyCode::Backspace => {
                entry.value.0.pop();
            }
            KeyCode::Char(c) if is_text(key.modifiers) => entry.value.0.push(c),
            KeyCode::Enter => {
                let entry = self.key_entry.take()?;
                if !entry.value.0.trim().is_empty() {
                    return Some(ClientCommand::SetProviderApiKey {
                        provider: entry.provider,
                        api_key: SecretText::new(entry.value.0),
                    });
                }
            }
            _ => {}
        }
        None
    }

    fn handle_editor(&mut self, key: KeyEvent) -> Option<ClientCommand> {
        let editor = self.editor.as_mut()?;
        if key.code == KeyCode::Esc {
            if editor.changed && !editor.discard {
                editor.discard = true;
            } else {
                self.editor = None;
            }
            return None;
        }
        if matches!(key.code, KeyCode::Char('s')) && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.message = Some("Saving...".to_string());
            let text = editor.text();
            editor.sent.push(Hidden(text.clone()));
            return Some(ClientCommand::UpdateSettings {
                raw_toml: SecretText::new(text),
                expected_sha256: Some(editor.base_sha256.clone()),
            });
        }
        self.message = None;
        editor.handle_key(key);
        None
    }

    pub(crate) fn set_stats(&mut self, stats: ProfileStats) {
        self.stats = Some(stats);
    }

    /// Takes a skill list that was requested here. `false` if it was not.
    pub(crate) fn take_skills(&mut self, skills: &[SkillInfo]) -> bool {
        if self.expected_lists == 0 {
            return false;
        }
        self.expected_lists -= 1;
        self.skill_cursor = self.skill_cursor.min(skills.len().saturating_sub(1));
        self.skills = Some(skills.to_vec());
        true
    }

    /// Shows settings from the daemon, asked for or changed by any client.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_config(
        &mut self,
        text: SecretText,
        sha256: String,
        provider_keys: Vec<ProviderKeyStatus>,
        available_backends: Vec<BackendAvailability>,
        restart_required: Vec<String>,
        problem: Option<String>,
        sandbox_support: Option<SandboxSupport>,
        reloaded: bool,
    ) {
        if let Some(editor) = &mut self.editor
            && sha256 != editor.base_sha256
        {
            if editor.text() == text.expose() {
                self.editor = None;
            } else if editor.sent.iter().any(|sent| sent.0 == text.expose()) {
                // Saved, but the user went on typing.
                editor.sent.clear();
                editor.base_sha256.clone_from(&sha256);
                editor.outdated = false;
            } else {
                editor.outdated = true;
            }
        }
        if reloaded {
            self.message = Some("Settings applied.".to_string());
        }
        self.config = Some(Config {
            text,
            sha256,
            provider_keys,
            available_backends,
            restart_required,
            problem,
            sandbox_support,
        });
    }

    pub(crate) fn set_update_result(&mut self, message: String) {
        self.update_result = Some(message);
    }

    pub(crate) fn set_storage(&mut self, report: DiskUsageReport) {
        self.storage = Some(report);
    }

    pub(crate) fn set_git_preferences(
        &mut self,
        worktrees: WorktreeLocation,
        origin: Option<(String, String)>,
        repos: Vec<RepoPullDiscovery>,
    ) {
        self.git = Some(GitPreferences {
            worktrees,
            origin,
            repos,
        });
    }

    pub(crate) fn set_repo_pull_discovery(&mut self, repos: Vec<RepoPullDiscovery>) {
        if let Some(git) = &mut self.git {
            git.repos = repos;
        }
    }

    pub(crate) fn set_cleaned(&mut self, removed: u32, kept: Vec<KeptWorktree>) {
        self.cleaned = Some((removed, kept));
    }

    /// Shows why the daemon refused a command.
    pub(crate) fn set_rejected(&mut self, reason: &str) {
        self.message = Some(format!("Refused: {reason}"));
    }

    /// Renders the modal over `area`.
    pub(crate) fn render(
        &self,
        frame: &mut Frame,
        area: Rect,
        context: SettingsContext<'_>,
        pending_approvals: usize,
        theme: Theme,
    ) {
        frame.render_widget(Clear, area);
        let hint = match pending_approvals {
            0 => "Tab: next | Esc: close".to_string(),
            1 => "[APPROVAL] an approval is waiting | Esc: close".to_string(),
            n => format!("[APPROVAL] {n} approvals waiting | Esc: close"),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme.border_focus())
            .title(format!("Settings ({hint})"));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.height < 3 {
            return;
        }
        let row = |y: u16| Rect::new(inner.x, y, inner.width, 1);
        frame.render_widget(Paragraph::new(self.tab_line(theme)), row(inner.y));
        frame.render_widget(
            Paragraph::new(self.status_line(theme)),
            row(inner.y + inner.height - 1),
        );
        let body = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 2);

        if let (SettingsTab::Config, Some(editor)) = (self.tab, &self.editor) {
            editor.render(frame, body);
            return;
        }
        let width = usize::from(body.width);
        let height = usize::from(body.height);
        let (lines, focus) = match self.tab {
            SettingsTab::Profile => (self.profile_lines(width, theme), None),
            SettingsTab::Skills => self.skill_lines(width, context, theme),
            SettingsTab::Config => {
                let lines = self.config_lines(context, theme);
                // The selected switch, or the warning that asks about it, stays visible.
                let focus = self.providers_open.then(|| match self.confirm {
                    Some(_) => lines.len().saturating_sub(1),
                    None => self.provider_cursor + 1,
                });
                (lines, focus)
            }
            SettingsTab::Storage => (self.storage_lines(context, theme), None),
        };
        let max_scroll = lines.len().saturating_sub(height);
        self.max_scroll.set(max_scroll);
        let scroll = match focus {
            Some(row) => (row + 1).saturating_sub(height),
            None => self.scroll,
        };
        let visible: Vec<Line<'_>> = lines
            .into_iter()
            .skip(scroll.min(max_scroll))
            .take(height)
            .collect();
        frame.render_widget(Paragraph::new(visible), body);
    }

    fn tab_line(&self, theme: Theme) -> Line<'static> {
        let mut spans = Vec::new();
        for tab in SettingsTab::ALL {
            let (label, style) = if tab == self.tab {
                (format!("[{}]", tab.label()), theme.selected())
            } else {
                (format!(" {} ", tab.label()), theme.inactive_tab())
            };
            spans.push(Span::styled(label, style));
            spans.push(Span::raw(" "));
        }
        Line::from(spans)
    }

    /// The last line: a question, the last result, or the keys of the tab.
    fn status_line(&self, theme: Theme) -> Line<'static> {
        let ask = theme.warning();
        if let Some(entry) = &self.key_entry {
            let count = entry.value.0.chars().count();
            let dots = "•".repeat(count.min(24));
            return Line::styled(
                format!(
                    "{} key: {dots} ({count}) | Enter: save | Esc: cancel",
                    provider_label(entry.provider)
                ),
                ask,
            );
        }
        match &self.confirm {
            Some(Confirm::DisableProvider(provider)) => {
                return Line::styled(
                    format!(
                        "Turn off {}? Existing chats keep working. y / n",
                        escape_untrusted(&provider.label())
                    ),
                    ask,
                );
            }
            Some(Confirm::CleanUp) => {
                return Line::styled("Remove worktrees without work of their own? y / n", ask);
            }
            Some(Confirm::DeleteKey(provider)) => {
                return Line::styled(
                    format!("Delete the stored {} key? y / n", provider_label(*provider)),
                    ask,
                );
            }
            Some(Confirm::ResetTuiDefaults) => {
                return Line::styled("Restore default TUI theme and shortcuts? y / n", ask);
            }
            None => {}
        }
        if let Some(editor) = &self.editor {
            if editor.discard {
                return Line::styled("Discard your changes? Esc: discard | any key: go on", ask);
            }
            if editor.outdated {
                return Line::styled(
                    "[WARN] The file changed elsewhere and cannot be saved over | Esc: discard",
                    ask,
                );
            }
        }
        if let Some(message) = &self.message {
            return Line::styled(escape_untrusted(message), ask);
        }
        let keys = match self.tab {
            SettingsTab::Profile => "d: range | r: refresh | Up/Down: scroll",
            SettingsTab::Skills => "Space: enable/disable | r: refresh | Up/Down: select",
            SettingsTab::Config if self.editor.is_some() => "Ctrl+S: save | Esc: cancel",
            SettingsTab::Config if self.providers_open => {
                "Up/Down: select | Space: turn on or off | Esc/p: back"
            }
            SettingsTab::Config => {
                "e: edit | p: providers | t: theme | R: reset TUI | a/o/g: key | A/O/G: delete"
            }
            SettingsTab::Storage => "c: clean up worktrees | r: refresh",
        };
        Line::styled(keys, theme.muted())
    }

    fn profile_lines(&self, width: usize, theme: Theme) -> Vec<Line<'static>> {
        let Some(stats) = &self.stats else {
            return vec![Line::from("Loading...")];
        };
        let range = match stats.days {
            0 => "All time".to_string(),
            days => format!("Last {days} days"),
        };
        let mut lines = vec![
            fields(
                &[
                    ("Tokens Used", compact(stats.total_tokens)),
                    ("Turns", stats.total_turns.to_string()),
                    ("Cost", cost(stats.total_cost_micros)),
                    ("Streak", days_label(stats.streak_days)),
                ],
                theme,
            ),
            fields(
                &[
                    ("Skill Calls", stats.skill_calls.to_string()),
                    ("Subagent Calls", stats.subagent_calls.to_string()),
                    ("MCP Tool Calls", stats.mcp_calls.to_string()),
                ],
                theme,
            ),
            heading(&range, theme),
        ];
        lines.extend(heatmap(stats, width, theme));
        if !stats.by_backend.is_empty() {
            lines.push(heading("By Backend", theme));
            lines.extend(usage_bars(&stats.by_backend, width, theme, |row| {
                row.backend.as_str().to_string()
            }));
        }
        if !stats.by_model.is_empty() {
            lines.push(heading("By Model", theme));
            lines.extend(usage_bars(&stats.by_model, width, theme, |row| {
                row.model.clone().unwrap_or_else(|| "unknown".to_string())
            }));
        }
        for (title, counts) in [
            ("Top Skills", &stats.top_skills),
            ("Top MCP Tools", &stats.top_mcp),
        ] {
            if !counts.is_empty() {
                lines.push(heading(title, theme));
                lines.extend(counts.iter().take(TOP_ROWS).map(count_line));
            }
        }
        lines
    }

    /// The lines of the tab, and the one that must stay visible.
    fn skill_lines(
        &self,
        width: usize,
        context: SettingsContext<'_>,
        theme: Theme,
    ) -> (Vec<Line<'static>>, Option<usize>) {
        if context.session_id.is_none() {
            return (vec![Line::from("Skills need a session.")], None);
        }
        let Some(skills) = &self.skills else {
            return (vec![Line::from("Loading...")], None);
        };
        if skills.is_empty() {
            return (vec![Line::from("No skills found.")], None);
        }
        let lines = skills
            .iter()
            .enumerate()
            .map(|(index, skill)| {
                let selected = index == self.skill_cursor;
                let (mark, state_style) = match skill.state {
                    SkillState::Active => ("[x]", theme.success()),
                    SkillState::Disabled => ("[ ]", theme.detail()),
                    SkillState::Shadowed => ("shadowed", theme.muted()),
                    SkillState::Untrusted => ("untrusted", theme.warning()),
                    SkillState::Invalid => ("invalid", theme.error()),
                };
                let scope = match skill.scope {
                    ExtensionScope::Global => "global",
                    ExtensionScope::Plugin => "plugin",
                    ExtensionScope::Project => "project",
                };
                let detail = skill
                    .detail
                    .as_deref()
                    .filter(|_| !matches!(skill.state, SkillState::Disabled))
                    .unwrap_or(&skill.description);
                let text = format!(
                    "{} {mark:<9} {scope:<7} {}  ~{} tokens  {}",
                    if selected { "▶" } else { " " },
                    escape_untrusted(&skill.name),
                    compact(skill.bytes.div_ceil(4)),
                    escape_untrusted(detail)
                );
                let style = if selected {
                    theme.selected()
                } else {
                    state_style
                };
                Line::styled(cut(&text, 0, width), style)
            })
            .collect();
        (lines, Some(self.skill_cursor))
    }

    fn config_lines(&self, context: SettingsContext<'_>, theme: Theme) -> Vec<Line<'static>> {
        let Some(config) = &self.config else {
            return vec![Line::from("Loading...")];
        };
        if self.providers_open {
            return self.provider_lines(context.provider_health, theme);
        }
        let mut lines = vec![heading("API Keys", theme)];
        for key in &config.provider_keys {
            let (source, style) = match key.source {
                ApiKeySource::None => ("not set", theme.muted()),
                ApiKeySource::Environment => (
                    "set, from the environment, which wins over a stored key",
                    theme.success(),
                ),
                ApiKeySource::Keychain => ("set, in the keychain", theme.success()),
            };
            lines.push(Line::from(vec![
                Span::raw(format!("  {:<10} ", provider_label(key.provider))),
                Span::styled(source, style),
            ]));
        }
        let off: Vec<String> = self
            .provider_rows(&[])
            .iter()
            .filter(|row| !row.enabled)
            .map(|row| escape_untrusted(&row.id.label()))
            .collect();
        if !off.is_empty() {
            lines.push(Line::styled(
                format!("Off for new chats: {}", off.join(", ")),
                theme.warning(),
            ));
        }
        if !config.restart_required.is_empty() {
            lines.push(Line::styled(
                format!(
                    "[WARN] Takes effect after a restart of Zeal: {}",
                    escape_untrusted(&config.restart_required.join(", "))
                ),
                theme.warning(),
            ));
        }
        lines.push(match &self.update_result {
            Some(result) => Line::from(format!("Updates: {}", escape_untrusted(result))),
            None => Line::from("Updates: no result yet (see [updates] channel in config.toml)"),
        });
        if config.problem.is_none() {
            lines.extend(tui_personalization_lines(config.text.expose(), theme));
            lines.extend(sandbox_lines(
                config.text.expose(),
                config.sandbox_support,
                theme,
            ));
            lines.extend(browser_lines(config.text.expose(), theme));
        }
        lines.push(heading("config.toml", theme));
        if let Some(problem) = &config.problem {
            lines.push(Line::styled(
                format!("  [ERR] {}", escape_untrusted(problem)),
                theme.error(),
            ));
        }
        if config.text.is_empty() {
            lines.push(Line::from("  (empty: all defaults)"));
        } else {
            // The daemon saves no secrets here, but the user may have typed one by hand.
            let text = redact_secrets(config.text.expose());
            lines.extend(
                text.lines()
                    .map(|line| Line::from(format!("  {}", escape_untrusted(line)))),
            );
        }
        lines
    }

    fn provider_lines(&self, health: &[ProviderHealthEntry], theme: Theme) -> Vec<Line<'static>> {
        let mut lines = vec![heading("Providers for new chats", theme)];
        for (idx, row) in self.provider_rows(health).iter().enumerate() {
            let selected = idx == self.provider_cursor;
            let mark = if selected { "▶" } else { " " };
            let (state, style) = if row.enabled {
                ("on ", theme.success())
            } else {
                ("off", theme.warning())
            };
            lines.push(Line::from(vec![
                Span::raw(format!(" {mark} ")),
                Span::styled(state, style),
                Span::raw(format!(
                    " {} - {}{}",
                    escape_untrusted(&row.id.label()),
                    row.ready_text,
                    // Only these two CLIs report a sign-in state.
                    match row.id {
                        ProviderId::Claude | ProviderId::Codex if row.ready => {
                            format!(" · {}", row.account_text)
                        }
                        _ => String::new(),
                    }
                )),
            ]));
            if selected && let Some(line) = lines.last_mut() {
                *line = line.clone().patch_style(theme.selected());
            }
            lines.extend(setup_lines(&row.id, health, theme));
        }
        if let Some(Confirm::DisableProvider(provider)) = &self.confirm {
            lines.push(Line::styled(
                "New chats, tasks, reviews and subagents will stop using it.",
                theme.warning(),
            ));
            lines.push(Line::styled(
                "Queued tasks wait. Sign-in and keys are kept. No switch to a paid API.",
                theme.warning(),
            ));
            let config = self
                .config
                .as_ref()
                .and_then(|c| ZealConfig::parse(Path::new("config.toml"), c.text.expose()).ok());
            if let Some(config) = config {
                let notes = disable_notes(provider, &self.provider_rows(health), &config);
                lines.extend(
                    notes
                        .iter()
                        .map(|note| Line::styled(escape_untrusted(note), theme.warning())),
                );
            }
        }
        lines
    }

    fn storage_lines(&self, context: SettingsContext<'_>, theme: Theme) -> Vec<Line<'static>> {
        if context.workspace_root.is_none() {
            return vec![Line::from("The workspace is not known yet.")];
        }
        let mut lines = Vec::new();
        match &self.storage {
            Some(report) => {
                lines.push(fields(&[("Database", bytes(report.db_bytes))], theme));
                lines.push(fields(
                    &[("Checkpoints", bytes(report.shadow_bytes))],
                    theme,
                ));
                lines.push(fields(
                    &[("Worktrees here", report.worktree_count.to_string())],
                    theme,
                ));
            }
            None => lines.push(Line::from("Loading...")),
        }
        if let Some(git) = &self.git {
            lines.extend(git_lines(git, theme));
        }
        if let Some((removed, kept)) = &self.cleaned {
            lines.push(heading(
                &format!("Cleanup: {removed} removed, {} kept", kept.len()),
                theme,
            ));
            for worktree in kept {
                lines.push(Line::from(format!(
                    "  {}: {}",
                    escape_untrusted(&worktree.worktree_id),
                    escape_untrusted(&worktree.reason)
                )));
            }
        }
        lines
    }
}

/// The install state of a CLI and the command to copy. Nothing here runs it.
fn setup_lines(
    provider: &ProviderId,
    health: &[ProviderHealthEntry],
    theme: Theme,
) -> Vec<Line<'static>> {
    let backend = match provider {
        ProviderId::Claude => BackendKind::Claude,
        ProviderId::Codex => BackendKind::Codex,
        _ => return Vec::new(),
    };
    let Some(setup) = health
        .iter()
        .find(|entry| entry.backend == backend)
        .and_then(|entry| entry.setup.as_ref())
        .filter(|setup| setup.state.needs_action())
    else {
        return Vec::new();
    };
    let mut lines = vec![Line::styled(
        format!("       {}", setup.state.label()),
        theme.warning(),
    )];
    lines.push(Line::from(match &setup.command {
        Some(command) => format!("       {}", escape_untrusted(command)),
        None => format!("       See {}", escape_untrusted(&setup.docs_url)),
    }));
    lines
}

/// Read-only. The folder is changed on the Config tab.
fn git_lines(git: &GitPreferences, theme: Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let location = &git.worktrees;
    if let Some(dir) = &location.effective_dir {
        let kind = if location.configured_root.is_some() {
            "Custom"
        } else {
            "Default"
        };
        lines.push(heading(&format!("New worktrees ({kind})"), theme));
        lines.push(Line::from(format!("  {}", escape_untrusted(dir))));
    }
    if let Some(problem) = &location.problem {
        lines.push(Line::from(format!(
            "  [WARN] {}",
            escape_untrusted(problem)
        )));
    }
    if let Some((owner, repo)) = &git.origin {
        let policy = git
            .repos
            .iter()
            .find(|choice| {
                choice.owner.eq_ignore_ascii_case(owner) && choice.repo.eq_ignore_ascii_case(repo)
            })
            .map_or("Per chat", |choice| match choice.policy {
                PullDiscoveryPolicy::PerChat => "Per chat",
                PullDiscoveryPolicy::On => "On",
                PullDiscoveryPolicy::Off => "Off",
            });
        lines.push(Line::from(format!(
            "Pull request discovery for {}/{}: {policy}",
            escape_untrusted(owner),
            escape_untrusted(repo)
        )));
    }
    lines
}

fn is_text(modifiers: KeyModifiers) -> bool {
    // AltGr arrives as Ctrl+Alt on Windows.
    let combined = KeyModifiers::CONTROL | KeyModifiers::ALT;
    !modifiers.intersects(combined) || modifiers.contains(combined)
}

const fn provider_label(provider: LlmProviderKind) -> &'static str {
    match provider {
        LlmProviderKind::Anthropic => "Anthropic",
        LlmProviderKind::OpenAi => "OpenAI",
        LlmProviderKind::Gemini => "Gemini",
    }
}

/// The `[tui]` theme, movement preset, and custom shortcut summary.
fn tui_personalization_lines(raw: &str, theme: Theme) -> Vec<Line<'static>> {
    let Ok(config) = ZealConfig::parse(Path::new("config.toml"), raw) else {
        return Vec::new();
    };
    let preset = ThemePreset::from_name(&config.tui.theme);
    let movement = match Preset::from_name(&config.keybindings.preset) {
        Preset::Standard => "standard",
        Preset::Vim => "vim",
        Preset::Emacs => "emacs",
    };
    let shortcuts = TuiShortcuts::from_config(&config.tui.shortcuts);
    let custom: Vec<String> = TuiShortcutAction::ALL
        .iter()
        .filter(|action| shortcuts.is_customized(**action))
        .map(|action| format!("{}={}", action.name(), shortcuts.label(*action)))
        .collect();
    let shortcut_summary = if custom.is_empty() {
        "defaults".to_string()
    } else {
        custom.join(", ")
    };
    let forced = if theme.mode().is_monochrome() {
        " (monochrome forced by NO_COLOR/TERM)"
    } else {
        ""
    };
    let mut lines = vec![
        heading("TUI Appearance & Shortcuts", theme),
        Line::from(format!(
            "  theme: {}{forced}  movement: {movement}  shortcuts: {shortcut_summary}",
            preset.as_str()
        )),
    ];
    for problem in shortcuts.problems() {
        lines.push(Line::styled(
            format!("  [WARN] {}", escape_untrusted(problem)),
            theme.warning(),
        ));
    }
    lines
}

/// The `[sandbox]` settings and enforced capabilities on the daemon's system.
fn sandbox_lines(raw: &str, support: Option<SandboxSupport>, theme: Theme) -> Vec<Line<'static>> {
    let Ok(config) = ZealConfig::parse(Path::new("config.toml"), raw) else {
        return Vec::new();
    };
    let sandbox = config.sandbox;
    let mode = match sandbox.mode {
        SandboxMode::Off => "off",
        SandboxMode::WorkspaceWrite => "workspace_write",
        SandboxMode::ReadOnly => "read_only",
    };
    let mut lines = vec![heading("Sandbox", theme)];
    lines.push(Line::from(format!(
        "  mode: {mode}  allow_network: {}  app_container: {}",
        sandbox.allow_network, sandbox.app_container
    )));
    if let Some(support) = support {
        let mut enforced = Vec::new();
        if sandbox.mode != SandboxMode::Off {
            if support.process_tree_kill {
                enforced.push("process_tree_kill");
            }
            if support.resource_quotas {
                enforced.push("resource_quotas");
            }
            if support.fs_write_isolation {
                enforced.push("fs_write_isolation");
            }
            if support.network_block {
                enforced.push("network_block");
            }
            if support.network_allowlist {
                enforced.push("network_allowlist");
            }
            if support.syscall_filter {
                enforced.push("syscall_filter");
            }
            if sandbox.app_container && support.app_container {
                enforced.push("app_container (experimental)");
            }
        }
        let summary = if enforced.is_empty() {
            "none".to_string()
        } else {
            enforced.join(", ")
        };
        lines.push(Line::from(format!("  enforced: {summary}")));
        if sandbox.mode != SandboxMode::Off && !support.fs_write_isolation && !sandbox.app_container
        {
            lines.push(Line::styled(
                "  note: default mode does not enforce OS filesystem write isolation or network blocking on this system.",
                theme.warning(),
            ));
        }
        if sandbox.app_container || support.app_container || cfg!(windows) {
            lines.push(Line::from(
                "  app_container: experimental (external-agent combinations are unverified).",
            ));
        }
    }
    lines
}

/// The `[browser]` settings in effect; nothing if the text cannot be read.
fn browser_lines(raw: &str, theme: Theme) -> Vec<Line<'static>> {
    let Ok(config) = ZealConfig::parse(Path::new("config.toml"), raw) else {
        return Vec::new();
    };
    let browser = config.browser;
    let shown = |text: &str| escape_untrusted(&redact_secrets(text));
    let list = |entries: &[String]| {
        if entries.is_empty() {
            "(none)".to_string()
        } else {
            shown(&entries.join(", "))
        }
    };
    let executable = browser.executable.as_ref().map_or_else(
        || "automatic".to_string(),
        |path| shown(&path.to_string_lossy()),
    );
    let viewport = match browser.viewport {
        BrowserViewport::Desktop => "desktop",
        BrowserViewport::Mobile => "mobile",
    };
    let links = match browser.open_links {
        LinkTarget::System => "system",
        LinkTarget::Embedded => "embedded",
    };
    let search = match browser.search_provider {
        SearchProvider::Google => "google",
        SearchProvider::DuckDuckGo => "duckduckgo",
        SearchProvider::Bing => "bing",
        SearchProvider::Brave => "brave",
    };
    let mut lines = vec![heading("Browser", theme)];
    lines.extend(
        [
            format!("enabled: {}  viewport: {viewport}", browser.enabled),
            format!("executable: {executable}"),
            format!(
                "headless: {}  ephemeral_profile: {}  attach_errors: {}",
                browser.headless, browser.ephemeral_profile, browser.attach_errors
            ),
            format!("allowed_origins: {}", list(&browser.allowed_origins)),
            format!("blocked_origins: {}", list(&browser.blocked_origins)),
            format!(
                "open_links: {links}  search_provider: {search}  zoom_percent: {}",
                browser.zoom_percent
            ),
            format!("new_tab_url: {}", shown(&browser.new_tab_url)),
            "These, enabled and the lists apply at once, the rest at the next browser start."
                .to_string(),
            "Page JavaScript asks first, also in Auto-Workspace; only YOLO does not.".to_string(),
        ]
        .into_iter()
        .map(|line| Line::from(format!("  {line}"))),
    );
    lines
}

fn heading(text: &str, theme: Theme) -> Line<'static> {
    Line::styled(text.to_string(), theme.accent_bold())
}

fn fields(fields: &[(&str, String)], theme: Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, (name, value)) in fields.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" · "));
        }
        spans.push(Span::styled(format!("{name} "), theme.detail()));
        spans.push(Span::styled(value.clone(), theme.bold()));
    }
    Line::from(spans)
}

/// Seven rows from Monday to Sunday, one column per week, and a legend. A long history
/// shows only its latest weeks that fit into `width`.
fn heatmap(stats: &ProfileStats, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let mut days = stats.daily_heatmap.as_slice();
    let columns = (width.saturating_sub(4) / 2).max(1);
    if let Some(first) = days.first() {
        let start = weekday(&first.day).unwrap_or(0);
        let weeks = (start + days.len()).div_ceil(7);
        if weeks > columns {
            days = &days[(weeks - columns) * 7 - start..];
        }
    }
    let (Some(first), Some(last)) = (days.first(), days.last()) else {
        return vec![Line::from("No activity yet.")];
    };
    let start = weekday(&first.day).unwrap_or(0);
    let weeks = (start + days.len()).div_ceil(7);
    let mut lines = Vec::new();
    for (row, name) in WEEKDAYS.iter().enumerate() {
        let mut spans = vec![Span::styled(format!("{name} "), theme.muted())];
        for week in 0..weeks {
            let day = (week * 7 + row)
                .checked_sub(start)
                .and_then(|index| days.get(index));
            spans.push(match day {
                Some(day) => shade(day.intensity, theme),
                None => Span::raw("  "),
            });
        }
        lines.push(Line::from(spans));
    }
    let mut legend = vec![Span::styled(
        format!(
            "{} to {}   less ",
            escape_untrusted(&first.day),
            escape_untrusted(&last.day)
        ),
        theme.muted(),
    )];
    legend.extend((0..5).map(|level| shade(level, theme)));
    legend.push(Span::styled("more", theme.muted()));
    lines.push(Line::from(legend));
    lines
}

fn shade(intensity: u8, theme: Theme) -> Span<'static> {
    let level = usize::from(intensity).min(SHADES.len() - 1);
    let style = if level == 0 {
        theme.muted()
    } else {
        theme.success()
    };
    Span::styled(format!("{} ", SHADES[level]), style)
}

/// Days since Monday of a date written as `YYYY-MM-DD`.
fn weekday(day: &str) -> Option<usize> {
    let mut parts = day.splitn(3, '-').map(|part| part.parse::<usize>().ok());
    let (mut year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    if year == 0 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    const OFFSETS: [usize; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    if month < 3 {
        year -= 1;
    }
    let from_sunday = (year + year / 4 - year / 100 + year / 400 + OFFSETS[month - 1] + day) % 7;
    Some((from_sunday + 6) % 7)
}

fn usage_bars(
    rows: &[UsageRow],
    width: usize,
    theme: Theme,
    label: impl Fn(&UsageRow) -> String,
) -> Vec<Line<'static>> {
    let tokens = |row: &UsageRow| {
        row.input_tokens
            .unwrap_or(0)
            .saturating_add(row.output_tokens.unwrap_or(0))
    };
    let most = rows.iter().map(tokens).max().unwrap_or(0).max(1);
    let bar_width = width.saturating_sub(52).clamp(8, 40);
    let mut rows: Vec<&UsageRow> = rows.iter().collect();
    rows.sort_by_key(|row| std::cmp::Reverse(tokens(row)));
    rows.into_iter()
        .take(TOP_ROWS)
        .map(|row| {
            let share = tokens(row) as f64 / most as f64;
            let filled = (share * bar_width as f64).round() as usize;
            let bar = "█".repeat(filled.min(bar_width));
            Line::from(vec![
                Span::raw(format!(
                    "  {} ",
                    pad(&cut(&escape_untrusted(&label(row)), 0, 24), 24)
                )),
                Span::styled(pad(&bar, bar_width), theme.accent()),
                Span::raw(format!(
                    " {} tokens, {} turns",
                    compact(tokens(row)),
                    row.turns
                )),
            ])
        })
        .collect()
}

fn count_line(entry: &NamedCount) -> Line<'static> {
    Line::from(format!(
        "  {:>5}  {}",
        entry.count,
        escape_untrusted(&entry.name)
    ))
}

fn days_label(days: u32) -> String {
    match days {
        1 => "1 day".to_string(),
        days => format!("{days} days"),
    }
}

fn cost(micros: Option<u64>) -> String {
    micros.map_or("-".to_string(), |micros| {
        format!("${}.{:02}", micros / 1_000_000, micros % 1_000_000 / 10_000)
    })
}

/// `1234567` as `1.2M`.
fn compact(value: u64) -> String {
    for (unit, name) in [(1_000_000_000, "G"), (1_000_000, "M"), (1_000, "k")] {
        if value >= unit {
            return format!("{}.{}{name}", value / unit, value % unit / (unit / 10));
        }
    }
    value.to_string()
}

fn bytes(value: u64) -> String {
    for (unit, name) in [(1 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")] {
        if value >= unit {
            return format!("{}.{} {name}", value / unit, value % unit * 10 / unit);
        }
    }
    format!("{value} B")
}

fn columns(text: &str) -> usize {
    Span::raw(text).width()
}

fn pad(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(columns(text))))
}

/// The part of `text` between the columns `left` and `left + width`.
fn cut(text: &str, left: usize, width: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    for c in text.chars() {
        let end = at + columns(c.encode_utf8(&mut [0; 4]));
        if end > left + width {
            break;
        }
        if at >= left {
            out.push(c);
        }
        at = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use zeal_protocol::{BackendKind, DailyActivityBucket};

    const CONTEXT: SettingsContext<'static> = SettingsContext {
        session_id: Some("s1"),
        workspace_root: Some("E:\\work"),
        provider_health: &[],
    };

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(state: &mut SettingsModalState, text: &str) {
        for c in text.chars() {
            assert_eq!(
                state.handle_key(press(KeyCode::Char(c)), CONTEXT),
                Some(Vec::new())
            );
        }
    }

    fn draw(state: &SettingsModalState, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| state.render(frame, frame.area(), CONTEXT, 0, Theme::color()))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .chain(["\n"])
                    .collect::<String>()
            })
            .collect()
    }

    /// `count` days that end on Thursday 2026-12-24.
    fn stats(count: usize) -> ProfileStats {
        let mut date = (2026_u32, 12_u32, 24_u32);
        let mut days = Vec::new();
        for index in 0..count {
            days.push(DailyActivityBucket {
                day: format!("{}-{:02}-{:02}", date.0, date.1, date.2),
                total_tokens: 10,
                turn_count: 1,
                session_count: 1,
                top_backend: None,
                intensity: u8::try_from(index % 5).expect("small"),
            });
            date = match date {
                (year, 1, 1) => (year - 1, 12, 31),
                (year, month, 1) => {
                    let leap = year % 4 == 0;
                    let last = match month - 1 {
                        2 if leap => 29,
                        2 => 28,
                        4 | 6 | 9 | 11 => 30,
                        _ => 31,
                    };
                    (year, month - 1, last)
                }
                (year, month, day) => (year, month, day - 1),
            };
        }
        days.reverse();
        let row = |model: &str, tokens| UsageRow {
            backend: BackendKind::Native,
            provider: None,
            model: Some(model.to_string()),
            turns: 7,
            incomplete_turns: 0,
            has_gaps: false,
            input_tokens: Some(tokens),
            cached_tokens: None,
            output_tokens: None,
            cost_micros: None,
        };
        ProfileStats {
            days: u32::try_from(count).expect("small"),
            total_tokens: 1_234_567,
            total_turns: 42,
            total_cost_micros: Some(3_450_000),
            streak_days: 5,
            daily_heatmap: days,
            by_backend: vec![row("unused", 100)],
            by_model: vec![row("small-model", 100), row("big-model", 900)],
            skill_calls: 11,
            subagent_calls: 12,
            mcp_calls: 13,
            top_skills: vec![NamedCount {
                name: "deploy".to_string(),
                count: 8,
            }],
            top_mcp: vec![NamedCount {
                name: "files/read".to_string(),
                count: 6,
            }],
        }
    }

    fn open(tab: SettingsTab) -> SettingsModalState {
        let mut state = SettingsModalState::default();
        state.open(tab, CONTEXT);
        state
    }

    fn with_config(text: &str) -> SettingsModalState {
        let mut state = open(SettingsTab::Config);
        state.set_config(
            SecretText::new(text.to_string()),
            "hash-1".to_string(),
            vec![ProviderKeyStatus {
                provider: LlmProviderKind::Anthropic,
                source: ApiKeySource::Environment,
            }],
            Vec::new(),
            vec!["logging.level".to_string()],
            None,
            None,
            false,
        );
        state
    }

    fn skill(name: &str, state: SkillState) -> SkillInfo {
        SkillInfo {
            name: name.to_string(),
            description: "does things".to_string(),
            scope: ExtensionScope::Global,
            path: String::new(),
            bytes: 400,
            state,
            detail: None,
        }
    }

    #[test]
    fn tui_settings_renders_ascii_90_day_heatmap_and_counters() {
        let mut state = SettingsModalState::default();
        assert_eq!(
            state.open(SettingsTab::Profile, CONTEXT),
            vec![ClientCommand::GetProfileStats { days: 90 }]
        );
        state.set_stats(stats(90));
        let screen = draw(&state, 100, 30);
        for text in [
            "Tokens Used 1.2M",
            "Turns 42",
            "Cost $3.45",
            "Streak 5 days",
            "Skill Calls 11",
            "Subagent Calls 12",
            "MCP Tool Calls 13",
            "Last 90 days",
            "2026-09-26 to 2026-12-24",
            "big-model",
            "deploy",
            "files/read",
        ] {
            assert!(screen.contains(text), "no {text:?} in\n{screen}");
        }
        for glyph in SHADES {
            assert!(screen.contains(glyph), "no {glyph:?} in\n{screen}");
        }
        // The last day is a Thursday, so the last column ends there.
        let row = |name: &str| {
            let line = screen
                .lines()
                .find(|line| line.starts_with(&format!("│{name} ")))
                .unwrap_or_else(|| panic!("no row {name} in\n{screen}"));
            line.trim_end_matches(['│', ' ']).chars().count()
        };
        assert_eq!(row("Mon"), row("Thu"));
        assert_eq!(row("Fri"), row("Thu") - 2);
        assert!(screen.find("big-model") < screen.find("small-model"));
    }

    #[test]
    fn weekdays_follow_the_calendar() {
        assert_eq!(weekday("2026-12-24"), Some(3));
        assert_eq!(weekday("2024-02-29"), Some(3));
        assert_eq!(weekday("2000-01-01"), Some(5));
        for text in ["", "2026", "2026-13-01", "2026-00-01", "x-y-z"] {
            assert_eq!(weekday(text), None, "{text}");
        }
    }

    #[test]
    fn a_long_history_shows_its_latest_weeks() {
        let mut state = open(SettingsTab::Profile);
        state.set_stats(stats(800));
        let screen = draw(&state, 80, 24);
        assert!(screen.contains("to 2026-12-24"), "{screen}");
        assert!(!screen.contains("2024-"), "{screen}");
        for line in screen.lines() {
            assert!(line.ends_with(['│', '┐', '┘']), "{screen}");
        }
    }

    #[test]
    fn the_config_tab_shows_the_browser_section() {
        let state =
            with_config("[browser]\nviewport = \"mobile\"\nblocked_origins = [\"ads.test\"]\n");
        let screen = draw(&state, 120, 40);
        for text in [
            "Browser",
            "enabled: true",
            "executable: automatic",
            "viewport: mobile",
            "headless: true",
            "ephemeral_profile: false",
            "attach_errors: true",
            "allowed_origins: (none)",
            "blocked_origins: ads.test",
            "open_links: system  search_provider: google  zoom_percent: 100",
            "new_tab_url: https://www.google.com/",
            "at the next browser start",
            "only YOLO",
        ] {
            assert!(screen.contains(text), "no {text:?} in\n{screen}");
        }
    }

    #[test]
    fn the_range_changes_with_a_key() {
        let mut state = open(SettingsTab::Profile);
        for days in [30, 7, 0, 90] {
            assert_eq!(
                state.handle_key(press(KeyCode::Char('d')), CONTEXT),
                Some(vec![ClientCommand::GetProfileStats { days }])
            );
        }
    }

    #[test]
    fn every_tab_is_usable_at_80_by_24() {
        let mut state = open(SettingsTab::Profile);
        state.set_stats(stats(90));
        let screen = draw(&state, 80, 24);
        assert!(screen.contains("MCP Tool Calls 13"), "{screen}");
        assert!(screen.contains("d: range"), "{screen}");
        // What does not fit can be reached by scrolling.
        for _ in 0..40 {
            state.handle_key(press(KeyCode::Down), CONTEXT);
        }
        assert!(draw(&state, 80, 24).contains("files/read"));

        let mut state = with_config("[permissions]\n");
        let screen = draw(&state, 80, 24);
        for text in [
            "Anthropic  set, from the environment",
            "after a restart of Zeal: logging.level",
            "[permissions]",
            "A/O/G: delete",
        ] {
            assert!(screen.contains(text), "no {text:?} in\n{screen}");
        }

        state.handle_key(press(KeyCode::Tab), CONTEXT);
        state.set_storage(DiskUsageReport {
            db_bytes: 1536,
            shadow_bytes: 5 << 20,
            worktree_count: 2,
        });
        state.set_cleaned(
            1,
            vec![KeptWorktree {
                worktree_id: "wt-1".to_string(),
                path: String::new(),
                reason: "it has uncommitted changes".to_string(),
            }],
        );
        let screen = draw(&state, 80, 24);
        for text in [
            "Database 1.5 KiB",
            "Checkpoints 5.0 MiB",
            "Worktrees here 2",
            "1 removed, 1 kept",
            "wt-1: it has uncommitted changes",
        ] {
            assert!(screen.contains(text), "no {text:?} in\n{screen}");
        }
        // No size may panic.
        for (width, height) in [(1, 1), (3, 3), (10, 5), (20, 4)] {
            draw(&state, width, height);
        }
    }

    #[test]
    fn a_typed_api_key_is_never_shown_or_logged() {
        const KEY: &str = "sk-test-0123456789abcdef";
        let mut state = with_config("");
        type_text(&mut state, "a");
        type_text(&mut state, KEY);
        let screen = draw(&state, 100, 30);
        assert!(screen.contains("Anthropic key: ••••"), "{screen}");
        for length in 3..=KEY.len() {
            assert!(!screen.contains(&KEY[..length]), "{screen}");
        }
        assert!(!format!("{state:?}").contains("sk-test"));

        let commands = state
            .handle_key(press(KeyCode::Enter), CONTEXT)
            .expect("stays open");
        assert_eq!(
            commands,
            vec![ClientCommand::SetProviderApiKey {
                provider: LlmProviderKind::Anthropic,
                api_key: SecretText::new(KEY.to_string()),
            }]
        );
        assert!(!format!("{commands:?}").contains("sk-test"));
        assert!(!draw(&state, 100, 30).contains('•'));

        // Leaving the modal forgets a key that was not sent.
        type_text(&mut state, "o");
        type_text(&mut state, KEY);
        state.close();
        assert!(state.key_entry.is_none());
        // Escape goes back to the tab and keeps the modal open.
        type_text(&mut state, "gabc");
        assert_eq!(
            state.handle_key(press(KeyCode::Esc), CONTEXT),
            Some(Vec::new())
        );
        assert_eq!(state.handle_key(press(KeyCode::Esc), CONTEXT), None);
    }

    #[test]
    fn deleting_a_key_and_cleaning_up_need_a_confirmation() {
        let mut state = with_config("");
        type_text(&mut state, "O");
        assert!(draw(&state, 80, 24).contains("Delete the stored OpenAI key?"));
        type_text(&mut state, "n");
        type_text(&mut state, "O");
        assert_eq!(
            state.handle_key(press(KeyCode::Char('y')), CONTEXT),
            Some(vec![ClientCommand::DeleteProviderApiKey {
                provider: LlmProviderKind::OpenAi,
            }])
        );

        let mut state = open(SettingsTab::Storage);
        type_text(&mut state, "cn");
        type_text(&mut state, "c");
        let workspace_root = CONTEXT.workspace_root.expect("root").to_string();
        assert_eq!(
            state.handle_key(press(KeyCode::Char('y')), CONTEXT),
            Some(vec![
                ClientCommand::CleanupOrphanWorktrees {
                    workspace_root: workspace_root.clone(),
                },
                ClientCommand::GetDiskUsage { workspace_root },
            ])
        );
    }

    #[test]
    fn skills_are_switched_and_loaded_again() {
        let mut state = open(SettingsTab::Skills);
        assert!(state.take_skills(&[
            skill("deploy", SkillState::Active),
            skill("lint", SkillState::Disabled),
            skill("secret", SkillState::Untrusted),
        ]));
        // The next list belongs to a slash command.
        assert!(!state.take_skills(&[]));
        assert!(draw(&state, 80, 24).contains("~100 tokens"));

        let toggled = |name: &str, enabled| {
            Some(vec![
                ClientCommand::ToggleSkill {
                    skill_id: name.to_string(),
                    enabled,
                    workspace_root: CONTEXT.workspace_root.map(str::to_string),
                },
                ClientCommand::ListExtensions {
                    session_id: "s1".to_string(),
                },
            ])
        };
        let space = press(KeyCode::Char(' '));
        assert_eq!(state.handle_key(space, CONTEXT), toggled("deploy", false));
        state.handle_key(press(KeyCode::Down), CONTEXT);
        assert_eq!(state.handle_key(space, CONTEXT), toggled("lint", true));
        state.handle_key(press(KeyCode::Down), CONTEXT);
        assert_eq!(state.handle_key(space, CONTEXT), Some(Vec::new()));
        assert!(draw(&state, 80, 24).contains("Only an active or a disabled skill"));
    }

    #[test]
    fn text_from_the_daemon_cannot_control_the_terminal() {
        const EVIL: &str = "a\u{1b}[2Jb\u{202e}c\u{7}";
        let mut state = open(SettingsTab::Skills);
        let mut bad = skill(EVIL, SkillState::Active);
        bad.description = EVIL.to_string();
        state.take_skills(&[bad]);
        let mut screens = vec![draw(&state, 100, 30)];

        state.open(SettingsTab::Profile, CONTEXT);
        let mut evil = stats(3);
        evil.by_model[0].model = Some(EVIL.to_string());
        evil.top_skills[0].name = EVIL.to_string();
        evil.top_mcp[0].name = EVIL.to_string();
        evil.daily_heatmap[0].day = EVIL.to_string();
        state.set_stats(evil);
        screens.push(draw(&state, 100, 30));

        state.open(SettingsTab::Storage, CONTEXT);
        state.set_cleaned(
            0,
            vec![KeptWorktree {
                worktree_id: EVIL.to_string(),
                path: EVIL.to_string(),
                reason: EVIL.to_string(),
            }],
        );
        state.set_rejected(EVIL);
        state.set_git_preferences(
            WorktreeLocation {
                effective_dir: Some(EVIL.to_string()),
                problem: Some(EVIL.to_string()),
                ..WorktreeLocation::default()
            },
            Some((EVIL.to_string(), EVIL.to_string())),
            Vec::new(),
        );
        let screen = draw(&state, 100, 30);
        assert!(screen.contains("New worktrees (Default)"), "{screen}");
        screens.push(screen);

        let mut state = with_config(&format!("# {EVIL}"));
        screens.push(draw(&state, 100, 30));
        type_text(&mut state, "e");
        screens.push(draw(&state, 100, 30));

        for screen in screens {
            assert!(screen.contains('a'));
            assert!(
                !screen
                    .chars()
                    .any(|c| (c.is_control() && c != '\n') || c == '\u{202e}'),
                "{screen:?}"
            );
        }
    }

    fn save(state: &mut SettingsModalState) -> (String, Option<String>) {
        let commands = state
            .handle_key(
                KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                CONTEXT,
            )
            .expect("stays open");
        match commands.as_slice() {
            [
                ClientCommand::UpdateSettings {
                    raw_toml,
                    expected_sha256,
                },
            ] => (raw_toml.expose().to_string(), expected_sha256.clone()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_editor_keeps_line_ends_and_sends_the_hash_of_the_opened_text() {
        let text = "# é one\r\n[queue]\r\nmax = 1";
        let mut state = with_config(text);
        type_text(&mut state, "e");
        assert_eq!(
            save(&mut state),
            (text.to_string(), Some("hash-1".to_string()))
        );
        state.handle_key(press(KeyCode::PageDown), CONTEXT);
        state.handle_key(press(KeyCode::End), CONTEXT);
        type_text(&mut state, "2");
        state.handle_key(press(KeyCode::Enter), CONTEXT);
        type_text(&mut state, "x");
        assert_eq!(save(&mut state).0, "# é one\r\n[queue]\r\nmax = 12\r\nx");
        // Joining the lines again takes the line end away.
        state.handle_key(press(KeyCode::Backspace), CONTEXT);
        state.handle_key(press(KeyCode::Backspace), CONTEXT);
        state.handle_key(press(KeyCode::Backspace), CONTEXT);
        assert_eq!(save(&mut state).0, text);
        for _ in 0..3 {
            state.handle_key(press(KeyCode::Up), CONTEXT);
        }
        state.handle_key(press(KeyCode::Home), CONTEXT);
        state.handle_key(press(KeyCode::Right), CONTEXT);
        state.handle_key(press(KeyCode::Right), CONTEXT);
        state.handle_key(press(KeyCode::Delete), CONTEXT);
        assert_eq!(save(&mut state).0, "#  one\r\n[queue]\r\nmax = 1");
        assert!(!format!("{state:?}").contains("queue"));

        // An unsaved change is dropped only after a second Escape.
        state.handle_key(press(KeyCode::Esc), CONTEXT);
        assert!(draw(&state, 80, 24).contains("Discard your changes?"));
        type_text(&mut state, "z");
        assert!(!save(&mut state).0.contains('z'));
        state.handle_key(press(KeyCode::Esc), CONTEXT);
        state.handle_key(press(KeyCode::Esc), CONTEXT);
        assert!(state.editor.is_none());
    }

    #[test]
    fn a_reload_ends_a_saved_edit_and_marks_any_other_as_outdated() {
        let reload = |state: &mut SettingsModalState, text: &str, sha256: &str| {
            state.set_config(
                SecretText::new(text.to_string()),
                sha256.to_string(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                None,
                true,
            );
        };
        let mut state = with_config("a = 1\n");
        type_text(&mut state, "e#");
        reload(&mut state, "#a = 1\n", "hash-2");
        assert!(state.editor.is_none());
        let screen = draw(&state, 80, 24);
        assert!(screen.contains("Settings applied."), "{screen}");
        assert!(screen.contains("#a = 1"), "{screen}");

        type_text(&mut state, "e#");
        reload(&mut state, "a = 3\n", "hash-3");
        assert!(draw(&state, 80, 24).contains("The file changed elsewhere"));
        // The daemon refuses the save, because the old hash is sent.
        assert_eq!(
            save(&mut state),
            ("##a = 1\n".to_string(), Some("hash-2".to_string()))
        );

        // Text that was typed while the save was under way stays, and can be saved.
        let mut state = with_config("a = 1\n");
        type_text(&mut state, "e#");
        save(&mut state);
        type_text(&mut state, "!");
        reload(&mut state, "#a = 1\n", "hash-2");
        assert_eq!(
            save(&mut state),
            ("#!a = 1\n".to_string(), Some("hash-2".to_string()))
        );
    }

    #[test]
    fn the_editor_shows_a_secret_only_in_the_line_of_the_cursor() {
        const SECRET: &str = "sk-ant-api03-leaksecret1234567890";
        let mut state = with_config(&format!("a = 1\nkey = \"{SECRET}\"\n"));
        type_text(&mut state, "e");
        assert!(!draw(&state, 100, 24).contains("leaksecret"));
        state.handle_key(press(KeyCode::Down), CONTEXT);
        assert!(draw(&state, 100, 24).contains(SECRET));
    }

    #[test]
    fn a_text_that_is_not_in_effect_says_why() {
        let mut state = open(SettingsTab::Config);
        state.set_config(
            SecretText::new("a = [\n".to_string()),
            "hash".to_string(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some("this file is not in effect: line 1".to_string()),
            None,
            false,
        );
        assert!(draw(&state, 80, 24).contains("not in effect: line 1"));
    }

    #[test]
    fn config_tab_shows_sandbox_capabilities_and_default_limits() {
        let mut state = open(SettingsTab::Config);
        state.set_config(
            SecretText::new("[sandbox]\nmode = \"workspace_write\"\n".to_string()),
            "hash".to_string(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            Some(SandboxSupport {
                process_tree_kill: true,
                resource_quotas: true,
                fs_write_isolation: false,
                network_block: false,
                network_allowlist: false,
                syscall_filter: false,
                app_container: false,
            }),
            false,
        );
        let screen = draw(&state, 120, 32);
        assert!(screen.contains("Sandbox"), "{screen}");
        assert!(screen.contains("process_tree_kill"), "{screen}");
        assert!(screen.contains("resource_quotas"), "{screen}");
        assert!(
            screen.contains("does not enforce OS filesystem write isolation"),
            "{screen}"
        );
        assert!(!screen.contains("app_container (experimental)"), "{screen}");

        // When sandbox.mode = "off", enforced capabilities must report "none".
        state.set_config(
            SecretText::new("[sandbox]\nmode = \"off\"\n".to_string()),
            "hash-off".to_string(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            Some(SandboxSupport {
                process_tree_kill: true,
                resource_quotas: true,
                fs_write_isolation: false,
                network_block: false,
                network_allowlist: false,
                syscall_filter: false,
                app_container: true,
            }),
            false,
        );
        let off_screen = draw(&state, 120, 32);
        assert!(off_screen.contains("enforced: none"), "{off_screen}");
    }

    #[test]
    fn a_list_of_the_previous_session_is_dropped() {
        let mut state = open(SettingsTab::Skills);
        state.reset_for_session();
        state.open(SettingsTab::Skills, CONTEXT);
        assert!(state.drop_stale_list());
        assert!(!state.drop_stale_list());
        assert!(state.take_skills(&[skill("deploy", SkillState::Active)]));
    }

    #[test]
    fn settings_know_when_they_take_text() {
        let mut state = with_config("a = 1\n");
        assert!(!state.takes_text());

        // Opening the config editor takes text.
        type_text(&mut state, "e");
        assert!(state.takes_text());
        state.handle_key(press(KeyCode::Esc), CONTEXT);
        assert!(!state.takes_text());

        // Entering an API key takes text.
        type_text(&mut state, "a");
        assert!(state.takes_text());
        state.handle_key(press(KeyCode::Esc), CONTEXT);
        assert!(!state.takes_text());
    }

    #[test]
    fn space_turns_the_selected_provider_off_only_after_confirming() {
        let mut state = with_config("# mine\n");
        let health = [ProviderHealthEntry {
            backend: BackendKind::Claude,
            acp_agent: None,
            llm_provider: None,
            detail: None,
            status: zeal_protocol::ProviderHealthStatus::Ready,
            sign_in: Some(zeal_protocol::CliSignIn::SignedOut),
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: Vec::new(),
            last_checked_at: 1,
        }];
        if let Some(config) = state.config.as_mut() {
            config.available_backends = vec![BackendAvailability {
                backend: BackendKind::Claude,
                acp_agent: None,
                available: true,
            }];
        }
        let rows: String = state
            .provider_lines(&health, Theme::color())
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(
            rows.contains("Claude Code - Installed · Signed out"),
            "{rows}"
        );
        assert!(draw(&state, 80, 24).contains("p: providers"));
        let press = |state: &mut SettingsModalState, code| {
            state
                .handle_key(
                    KeyEvent::new(code, KeyModifiers::NONE),
                    SettingsContext::default(),
                )
                .expect("handled")
        };
        assert_eq!(
            press(&mut state, KeyCode::Char('p')),
            [ClientCommand::CheckProviderHealth]
        );
        let screen = draw(&state, 80, 24);
        assert!(screen.contains("on  Codex - Not installed"), "{screen}");
        press(&mut state, KeyCode::Down);
        assert!(press(&mut state, KeyCode::Char(' ')).is_empty());
        let screen = draw(&state, 80, 24);
        assert!(screen.contains("Turn off Codex?"), "{screen}");
        assert!(screen.contains("No switch to a paid API."), "{screen}");
        assert!(press(&mut state, KeyCode::Char('n')).is_empty());
        // The default provider says what turning it off does to new chats.
        press(&mut state, KeyCode::Up);
        press(&mut state, KeyCode::Char(' '));
        let screen = draw(&state, 80, 24);
        assert!(screen.contains("Claude Code is your default."), "{screen}");
        press(&mut state, KeyCode::Char('n'));

        // Every row is reachable, however many agents come before it.
        for _ in 0..20 {
            press(&mut state, KeyCode::Down);
        }
        let screen = draw(&state, 80, 12);
        assert!(screen.contains("▶ on  Gemini API"), "{screen}");
        for _ in 0..20 {
            press(&mut state, KeyCode::Up);
        }
        press(&mut state, KeyCode::Down);
        press(&mut state, KeyCode::Char(' '));
        let commands = press(&mut state, KeyCode::Char('y'));
        let [ClientCommand::UpdateSettings { raw_toml, .. }] = commands.as_slice() else {
            panic!("expected one save, got {commands:?}");
        };
        assert_eq!(
            raw_toml.expose(),
            "# mine\n\n[providers]\ndisabled = [\"codex\"]\n"
        );
    }
}
