//! Keys of the `[keybindings] preset` that move in lists and drawers, and
//! customizable global `[tui.shortcuts]` bindings.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeMap;

/// `[keybindings] preset`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Preset {
    #[default]
    Standard,
    Vim,
    Emacs,
}

impl Preset {
    /// A name this version does not know is the standard preset.
    pub(crate) fn from_name(name: &str) -> Self {
        match name {
            "vim" => Self::Vim,
            "emacs" => Self::Emacs,
            _ => Self::Standard,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Movement {
    Down,
    Up,
    PageDown,
    PageUp,
    First,
    Last,
}

/// What `key` moves. Arrow and page keys work in every preset and are not named here.
pub(crate) fn movement_for(preset: Preset, key: &KeyEvent) -> Option<Movement> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match (preset, ctrl, alt) {
        (Preset::Vim, false, false) => match c {
            'j' if !shift => Some(Movement::Down),
            'k' if !shift => Some(Movement::Up),
            'g' if !shift => Some(Movement::First),
            'G' => Some(Movement::Last),
            _ => None,
        },
        (Preset::Vim, true, false) => match c {
            'd' => Some(Movement::PageDown),
            'u' => Some(Movement::PageUp),
            _ => None,
        },
        (Preset::Emacs, true, false) => match c {
            'n' => Some(Movement::Down),
            'p' => Some(Movement::Up),
            'v' => Some(Movement::PageDown),
            _ => None,
        },
        (Preset::Emacs, false, true) => match c {
            'v' => Some(Movement::PageUp),
            '<' => Some(Movement::First),
            '>' => Some(Movement::Last),
            _ => None,
        },
        _ => None,
    }
}

/// Customizable global TUI actions configured under `[tui.shortcuts]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiShortcutAction {
    Help,
    Sessions,
    ModelMode,
    Handoff,
    ToolTree,
    Rewind,
    DiffReview,
    Queue,
    Trust,
    Settings,
}

impl TuiShortcutAction {
    /// All customizable TUI shortcut actions in display order.
    pub const ALL: [Self; 10] = [
        Self::Help,
        Self::Sessions,
        Self::ModelMode,
        Self::Handoff,
        Self::ToolTree,
        Self::Rewind,
        Self::DiffReview,
        Self::Queue,
        Self::Trust,
        Self::Settings,
    ];

    /// Config key name under `[tui.shortcuts]`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Help => "help",
            Self::Sessions => "sessions",
            Self::ModelMode => "model_mode",
            Self::Handoff => "handoff",
            Self::ToolTree => "tool_tree",
            Self::Rewind => "rewind",
            Self::DiffReview => "diff_review",
            Self::Queue => "queue",
            Self::Trust => "trust",
            Self::Settings => "settings",
        }
    }

    /// Human-readable description for help and settings views.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Help => "Toggle help overlay",
            Self::Sessions => "Sessions picker",
            Self::ModelMode => "Mode & backend picker",
            Self::Handoff => "Handoff to another backend",
            Self::ToolTree => "Expand/collapse tool tree",
            Self::Rewind => "Rewind to checkpoint",
            Self::DiffReview => "Diff review for worktrees",
            Self::Queue => "Task queue & subagents",
            Self::Trust => "Workspace trust review",
            Self::Settings => "Settings & profile",
        }
    }

    /// Default key binding for this action.
    #[must_use]
    pub const fn default_binding(self) -> TuiKeyBinding {
        match self {
            Self::Help => TuiKeyBinding::Function(1),
            Self::Sessions => TuiKeyBinding::Ctrl('b'),
            Self::ModelMode => TuiKeyBinding::Ctrl('p'),
            Self::Handoff => TuiKeyBinding::Ctrl('h'),
            Self::ToolTree => TuiKeyBinding::Ctrl('o'),
            Self::Rewind => TuiKeyBinding::Ctrl('r'),
            Self::DiffReview => TuiKeyBinding::Ctrl('d'),
            Self::Queue => TuiKeyBinding::Ctrl('q'),
            Self::Trust => TuiKeyBinding::Ctrl('t'),
            Self::Settings => TuiKeyBinding::Ctrl(','),
        }
    }
}

/// Key binding syntax supported for `[tui.shortcuts]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiKeyBinding {
    Ctrl(char),
    Function(u8),
}

impl TuiKeyBinding {
    /// Parses `ctrl+<key>` or `f1..f12` (case-insensitive), rejecting reserved
    /// terminal control keys (`ctrl+c`, `ctrl+s`, `ctrl+y`, `ctrl+m`, `ctrl+i`, `ctrl+[`).
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        let lower = text.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix('f')
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = rest.parse::<u8>()
            && (1..=12).contains(&n)
        {
            return Ok(Self::Function(n));
        }
        if let Some((modifier, key)) = lower.split_once('+') {
            let modifier = modifier.trim();
            let key = key.trim();
            if modifier == "ctrl" && key.len() == 1 && key.is_ascii() {
                let ch = key.as_bytes()[0] as char;
                if ch.is_ascii_graphic() {
                    if matches!(ch, 'c' | 's' | 'y' | 'm' | 'i' | '[') {
                        return Err("reserved key (ctrl+c/s/y/m/i/[ cannot be reassigned)");
                    }
                    return Ok(Self::Ctrl(ch));
                }
            }
        }
        Err("use ctrl+<key> or f1..f12")
    }

    /// Returns `true` when `key` matches this binding.
    #[must_use]
    pub fn matches(&self, key: &KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        match *self {
            Self::Ctrl(ch) => {
                key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char(c) if c.to_ascii_lowercase() == ch)
            }
            Self::Function(n) => {
                !key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::F(n)
            }
        }
    }

    /// Display label such as `F1` or `Ctrl+B`.
    #[must_use]
    pub fn label(&self) -> String {
        match *self {
            Self::Function(n) => format!("F{n}"),
            Self::Ctrl(ch) => format!("Ctrl+{}", ch.to_ascii_uppercase()),
        }
    }
}

/// Active TUI shortcut map and validation problems reported for `[tui.shortcuts]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiShortcuts {
    bindings: [TuiKeyBinding; 10],
    problems: Vec<String>,
}

impl Default for TuiShortcuts {
    fn default() -> Self {
        Self {
            bindings: TuiShortcutAction::ALL.map(TuiShortcutAction::default_binding),
            problems: Vec::new(),
        }
    }
}

impl TuiShortcuts {
    /// Applies user overrides from `[tui.shortcuts]`. Invalid, unknown, reserved,
    /// or conflicting entries keep their default binding and record a problem message.
    #[must_use]
    pub fn from_config(bindings: &BTreeMap<String, String>) -> Self {
        let mut result = Self::default();
        for (name, text) in bindings {
            let Some(index) = TuiShortcutAction::ALL
                .iter()
                .position(|action| action.name() == name)
            else {
                result
                    .problems
                    .push(format!("{name}: unknown TUI shortcut action"));
                continue;
            };
            match TuiKeyBinding::parse(text) {
                Ok(binding) => result.bindings[index] = binding,
                Err(reason) => result.problems.push(format!("{name}: {reason}")),
            }
        }
        // Revert colliding customized actions to their defaults until conflict-free.
        // Pure swaps between two actions leave no collision and succeed cleanly.
        while let Some((index, other)) = result.first_conflict() {
            let action = TuiShortcutAction::ALL[index];
            result.problems.push(format!(
                "{}: {} is already used for {}",
                action.name(),
                result.bindings[index].label(),
                TuiShortcutAction::ALL[other].name()
            ));
            result.bindings[index] = action.default_binding();
        }
        result
    }

    fn first_conflict(&self) -> Option<(usize, usize)> {
        (0..self.bindings.len()).find_map(|index| {
            if self.bindings[index] == TuiShortcutAction::ALL[index].default_binding() {
                return None;
            }
            (0..self.bindings.len())
                .find(|other| *other != index && self.bindings[*other] == self.bindings[index])
                .map(|other| (index, other))
        })
    }

    /// Returns the action bound to `key`, if any.
    #[must_use]
    pub fn action_for(&self, key: &KeyEvent) -> Option<TuiShortcutAction> {
        self.bindings
            .iter()
            .position(|binding| binding.matches(key))
            .map(|index| TuiShortcutAction::ALL[index])
    }

    /// Returns `true` when `key` triggers `action`.
    #[must_use]
    pub fn matches(&self, action: TuiShortcutAction, key: &KeyEvent) -> bool {
        self.bindings[action as usize].matches(key)
    }

    /// Display label for `action`'s active binding.
    #[must_use]
    pub fn label(&self, action: TuiShortcutAction) -> String {
        self.bindings[action as usize].label()
    }

    /// Returns `true` when `action` differs from its default binding.
    #[must_use]
    pub fn is_customized(&self, action: TuiShortcutAction) -> bool {
        self.bindings[action as usize] != action.default_binding()
    }

    /// Returns `true` when any action uses a non-default binding.
    #[must_use]
    pub fn has_customizations(&self) -> bool {
        TuiShortcutAction::ALL
            .iter()
            .any(|action| self.is_customized(*action))
    }

    /// Validation and conflict problems from `[tui.shortcuts]`.
    #[must_use]
    pub fn problems(&self) -> &[String] {
        &self.problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{ActiveModal, TuiApp};
    use crate::settings_view::SettingsTab;
    use crate::{ConnectionMode, UiAction, handle_terminal_event};
    use crossterm::event::{Event, KeyEventKind};
    use zeal_protocol::{
        AutonomyMode, BackendKind, CheckpointKind, CheckpointSummary, ClientCommand, DiffHunk,
        DiffLine, DiffLineKind, EventEnvelope, ExtensionScope, FileDiff, FileDiffStatus,
        ProjectConfigFile, SecretText, ServerEvent, SessionSummary, SkillInfo, SkillState,
        TaskIsolation, TaskStatus, TaskSummary, WorkspaceTrustState,
    };

    type Key = (KeyCode, KeyModifiers);

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    const fn ch(c: char, modifiers: KeyModifiers) -> Key {
        (KeyCode::Char(c), modifiers)
    }

    /// Down, up, page down, page up, first and last of a preset.
    fn keys_of(preset: &str) -> [Key; 6] {
        if preset == "vim" {
            [
                ch('j', NONE),
                ch('k', NONE),
                ch('d', CTRL),
                ch('u', CTRL),
                ch('g', NONE),
                ch('G', SHIFT),
            ]
        } else {
            [
                ch('n', CTRL),
                ch('p', CTRL),
                ch('v', CTRL),
                ch('v', ALT),
                ch('<', ALT),
                ch('>', ALT),
            ]
        }
    }

    fn press(app: &mut TuiApp, (code, modifiers): Key) -> UiAction {
        let event = KeyEvent::new_with_kind(code, modifiers, KeyEventKind::Press);
        handle_terminal_event(app, Event::Key(event))
    }

    fn apply(app: &mut TuiApp, event: ServerEvent) {
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 0,
            event,
        });
    }

    /// A reply to this client, which the trust state has to be.
    fn reply(app: &mut TuiApp, event: ServerEvent) {
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event,
        });
    }

    fn settings(preset: &str) -> ServerEvent {
        ServerEvent::SettingsReloaded {
            raw_toml: SecretText::new(format!("[keybindings]\npreset = \"{preset}\"\n")),
            sha256: preset.to_string(),
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        }
    }

    fn app_with(preset: &str) -> TuiApp {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        apply(
            &mut app,
            ServerEvent::ReplayComplete {
                session_id: "s1".to_string(),
                last_seq: 0,
            },
        );
        apply(&mut app, settings(preset));
        app.take_commands();
        app
    }

    fn session(id: usize) -> SessionSummary {
        SessionSummary {
            account: None,
            session_id: format!("s{id}"),
            title: format!("Session {id}"),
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
        }
    }

    fn checkpoint(id: usize) -> CheckpointSummary {
        CheckpointSummary {
            checkpoint_id: format!("c{id}"),
            kind: CheckpointKind::Turn,
            summary: format!("step {id}"),
            created_at: 0,
            skipped_files: 0,
        }
    }

    fn task(id: usize) -> TaskSummary {
        TaskSummary {
            id: format!("t{id}"),
            workspace_root: "/repo".to_string(),
            prompt: "work".to_string(),
            backend: None,
            acp_agent: None,
            isolation: TaskIsolation::Worktree,
            autonomy_mode: AutonomyMode::Supervised,
            status: TaskStatus::Running,
            session_id: Some(format!("task-session-{id}")),
            worktree_id: None,
            error: None,
            created_at: 0,
            finished_at: None,
        }
    }

    fn selected(app: &TuiApp) -> usize {
        match *app.active_modal() {
            ActiveModal::Sessions { selected }
            | ActiveModal::ModelMode { selected }
            | ActiveModal::Handoff { selected }
            | ActiveModal::Rewind { selected, .. } => selected,
            ActiveModal::Trust { scroll } => scroll,
            ref other => panic!("no selection in {other:?}"),
        }
    }

    fn draw(app: &TuiApp) {
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.render(frame)).expect("draw");
    }

    /// Every movement key in turn, checked against what `position` says is selected.
    fn check_moves(app: &mut TuiApp, preset: &str, position: impl Fn(&mut TuiApp) -> usize) {
        let [down, up, page_down, page_up, first, last] = keys_of(preset);
        let name = format!("{preset} {:?}", app.active_modal());
        press(app, first);
        assert_eq!(position(app), 0, "first, {name}");
        press(app, down);
        assert_eq!(position(app), 1, "down, {name}");
        press(app, up);
        assert_eq!(position(app), 0, "up, {name}");
        press(app, last);
        let end = position(app);
        assert!(end >= 2, "last, {name}");
        press(app, page_up);
        assert_eq!(position(app), end.saturating_sub(10), "page up, {name}");
        press(app, first);
        press(app, page_down);
        assert_eq!(position(app), end.min(10), "page down, {name}");
        press(app, first);
    }

    #[test]
    fn movement_keys_move_in_every_list() {
        for preset in ["vim", "emacs"] {
            // Sessions, with more rows than a page.
            let mut app = app_with(preset);
            app.open_sessions_modal();
            apply(
                &mut app,
                ServerEvent::SessionList {
                    sessions: (0..25).map(session).collect(),
                },
            );
            check_moves(&mut app, preset, |app| selected(app));

            app.open_model_mode_modal();
            check_moves(&mut app, preset, |app| selected(app));
            app.open_handoff_modal();
            check_moves(&mut app, preset, |app| selected(app));

            app.open_rewind_modal();
            apply(
                &mut app,
                ServerEvent::CheckpointList {
                    session_id: "s1".to_string(),
                    checkpoints: (0..25).map(checkpoint).collect(),
                },
            );
            check_moves(&mut app, preset, |app| selected(app));

            app.open_queue_modal();
            apply(
                &mut app,
                ServerEvent::TaskQueueUpdated {
                    tasks: (0..25).map(task).collect(),
                },
            );
            check_moves(&mut app, preset, |app| {
                let id = app.queue_selected_session_id().expect("task");
                id.rsplit('-')
                    .next()
                    .expect("number")
                    .parse()
                    .expect("number")
            });

            // Trust review.
            let mut app = app_with(preset);
            app.request_trust_review();
            reply(
                &mut app,
                ServerEvent::WorkspaceTrustStatus {
                    workspace_root: "/repo".to_string(),
                    state: WorkspaceTrustState::Untrusted,
                    bundle_sha256: Some("ab".repeat(32)),
                    files: vec![ProjectConfigFile {
                        path: ".zeal/hooks.toml".to_string(),
                        content: "line\n".repeat(80),
                    }],
                    notices: Vec::new(),
                },
            );
            draw(&app);
            assert!(matches!(app.active_modal(), ActiveModal::Trust { .. }));
            check_moves(&mut app, preset, |app| selected(app));

            // Diff review: the toggled hunk shows where the cursor was.
            let mut app = app_with(preset);
            app.open_diff_review_modal();
            let hunk = |id: usize| DiffHunk {
                id: format!("h{id}"),
                old_start: 1,
                old_lines: 0,
                new_start: 1,
                new_lines: 1,
                lines: vec![DiffLine {
                    kind: DiffLineKind::Add,
                    content: "x".to_string(),
                }],
            };
            apply(
                &mut app,
                ServerEvent::DiffUpdated {
                    worktree_id: "w".to_string(),
                    files: vec![FileDiff {
                        path: "a".to_string(),
                        status: FileDiffStatus::Modified,
                        hunks: (0..25).map(hunk).collect(),
                    }],
                },
            );
            check_moves(&mut app, preset, |app| {
                let applied = |app: &TuiApp| match app.diff_apply_command() {
                    Some(ClientCommand::ApplyWorktreeHunks {
                        selected_hunk_ids, ..
                    }) => selected_hunk_ids,
                    other => panic!("{other:?}"),
                };
                let before = applied(app);
                press(app, ch(' ', NONE));
                let after = applied(app);
                press(app, ch(' ', NONE));
                let toggled = before.iter().find(|id| !after.contains(id)).expect("hunk");
                toggled[1..].parse().expect("number")
            });

            // Settings list.
            let mut app = app_with(preset);
            app.open_settings_modal(SettingsTab::Skills);
            app.take_commands();
            let skill = |id: usize| SkillInfo {
                name: format!("k{id}"),
                description: String::new(),
                scope: ExtensionScope::Global,
                path: String::new(),
                bytes: 0,
                state: SkillState::Active,
                detail: None,
            };
            apply(
                &mut app,
                ServerEvent::ExtensionList {
                    servers: Vec::new(),
                    plugins: Vec::new(),
                    skills: (0..25).map(skill).collect(),
                },
            );
            check_moves(&mut app, preset, |app| {
                app.take_commands();
                press(app, ch(' ', NONE));
                let commands = app.take_commands();
                let Some(ClientCommand::ToggleSkill { skill_id, .. }) = commands.first() else {
                    panic!("{commands:?}");
                };
                skill_id[1..].parse().expect("number")
            });
        }
    }

    #[test]
    fn standard_has_no_movement_keys_of_its_own() {
        let mut app = app_with("standard");
        app.open_model_mode_modal();
        for key in keys_of("vim") {
            if key.1 != CTRL {
                press(&mut app, key);
            }
        }
        assert_eq!(selected(&app), 0);
        // Ctrl+P keeps its meaning and closes the picker.
        press(&mut app, ch('p', CTRL));
        assert_eq!(app.active_modal(), &ActiveModal::None);
    }

    #[test]
    fn letters_of_a_list_keep_their_meaning() {
        for preset in ["vim", "emacs"] {
            let mut app = app_with(preset);
            app.open_settings_modal(SettingsTab::Config);
            // `g` asks for the Gemini key and takes what is typed next.
            press(&mut app, ch('g', NONE));
            for key in ['j', 'k', 'g', 'G', 'm'] {
                press(&mut app, ch(key, NONE));
            }
            app.take_commands();
            press(&mut app, (KeyCode::Enter, NONE));
            let commands = app.take_commands();
            let Some(ClientCommand::SetProviderApiKey { api_key, .. }) = commands.first() else {
                panic!("{preset}: {commands:?}");
            };
            assert_eq!(api_key.expose(), "jkgGm", "{preset}");

            app.open_settings_modal(SettingsTab::Storage);
            reply(
                &mut app,
                ServerEvent::WorkspaceTrustStatus {
                    workspace_root: "/repo".to_string(),
                    state: WorkspaceTrustState::NotRequired,
                    bundle_sha256: None,
                    files: Vec::new(),
                    notices: Vec::new(),
                },
            );
            app.take_commands();
            press(&mut app, ch('c', NONE));
            press(&mut app, ch('y', NONE));
            assert!(
                app.take_commands()
                    .iter()
                    .any(|command| matches!(command, ClientCommand::CleanupOrphanWorktrees { .. })),
                "{preset}"
            );

            // `c` cancels a queued task.
            app.close_modal();
            app.open_queue_modal();
            apply(
                &mut app,
                ServerEvent::TaskQueueUpdated {
                    tasks: vec![task(0)],
                },
            );
            assert!(matches!(
                press(&mut app, ch('c', NONE)),
                UiAction::SendCommand(ClientCommand::CancelTask { .. })
            ));

            // `m`, `x` and space in the diff review; `r` and `f` are not movement keys.
            app.close_modal();
            app.open_diff_review_modal();
            for c in ['m', 'x', 'r', 'f', 'c', ' ', 'y'] {
                let key = KeyEvent::new(KeyCode::Char(c), NONE);
                assert_eq!(movement_for(Preset::from_name(preset), &key), None, "{c}");
            }
        }
    }

    #[test]
    fn movement_never_answers_an_approval() {
        for preset in ["vim", "emacs"] {
            let mut app = app_with(preset);
            apply(
                &mut app,
                ServerEvent::PermissionRequested {
                    request_id: "r1".to_string(),
                    session_id: "s1".to_string(),
                    tool_name: "Bash".to_string(),
                    summary: "run".to_string(),
                    detail: "{}".to_string(),
                    details: None,
                },
            );
            for open_list in [false, true] {
                if open_list {
                    app.open_model_mode_modal();
                }
                for key in keys_of(preset) {
                    let action = press(&mut app, key);
                    assert!(
                        !matches!(
                            action,
                            UiAction::SendCommand(
                                ClientCommand::ApprovePermission { .. }
                                    | ClientCommand::DenyPermission { .. }
                            )
                        ),
                        "{preset} {key:?}"
                    );
                    assert!(app.pending_approval().is_some(), "{preset} {key:?}");
                }
            }
            // The global keys keep their meaning while the question is shown.
            app.close_modal();
            app.open_model_mode_modal();
            if preset == "emacs" {
                press(&mut app, ch('p', CTRL));
                assert_eq!(app.active_modal(), &ActiveModal::None);
            }
        }
    }

    #[test]
    fn typing_j_in_the_input_types_j() {
        let mut app = app_with("vim");
        for c in ['j', 'k', 'g', 'G'] {
            press(&mut app, ch(c, NONE));
        }
        assert_eq!(app.input(), "jkgG");
    }

    #[test]
    fn ctrl_d_pages_in_a_list_and_opens_the_diff_elsewhere() {
        let mut app = app_with("vim");
        app.open_handoff_modal();
        press(&mut app, ch('d', CTRL));
        assert!(matches!(app.active_modal(), ActiveModal::Handoff { .. }));
        assert!(selected(&app) > 0);
        app.close_modal();
        press(&mut app, ch('d', CTRL));
        assert_eq!(app.active_modal(), &ActiveModal::DiffReview);
    }

    #[test]
    fn ctrl_p_moves_in_a_list_and_opens_the_mode_picker_elsewhere() {
        let mut app = app_with("emacs");
        app.open_handoff_modal();
        press(&mut app, ch('n', CTRL));
        press(&mut app, ch('p', CTRL));
        assert_eq!(app.active_modal(), &ActiveModal::Handoff { selected: 0 });
        app.close_modal();
        press(&mut app, ch('p', CTRL));
        assert!(matches!(app.active_modal(), ActiveModal::ModelMode { .. }));
    }

    #[test]
    fn ctrl_c_always_quits() {
        for preset in ["standard", "vim", "emacs"] {
            let mut app = app_with(preset);
            assert_eq!(press(&mut app, ch('c', CTRL)), UiAction::Quit);
            app.open_sessions_modal();
            assert_eq!(press(&mut app, ch('c', CTRL)), UiAction::Quit);
            app.open_settings_modal(SettingsTab::Config);
            assert_eq!(press(&mut app, ch('c', CTRL)), UiAction::Quit);
        }
    }

    #[test]
    fn the_editor_and_key_entry_get_all_letters() {
        for preset in ["vim", "emacs"] {
            let mut app = app_with(preset);
            app.open_settings_modal(SettingsTab::Config);
            press(&mut app, ch('e', NONE));
            for c in ['j', 'k', 'g', 'G'] {
                press(&mut app, ch(c, NONE));
            }
            // Movement keys with Ctrl or Alt do not move the cursor either.
            for key in keys_of("emacs") {
                press(&mut app, key);
            }
            app.take_commands();
            press(&mut app, ch('s', CTRL));
            let commands = app.take_commands();
            let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = commands.first() else {
                panic!("{commands:?}");
            };
            assert!(
                raw_toml.expose().starts_with("jkgG[keybindings]"),
                "{preset}"
            );
        }
    }

    #[test]
    fn a_changed_preset_applies_at_once() {
        let mut app = app_with("standard");
        app.open_model_mode_modal();
        press(&mut app, ch('j', NONE));
        assert_eq!(selected(&app), 0);
        apply(&mut app, settings("vim"));
        press(&mut app, ch('j', NONE));
        assert_eq!(selected(&app), 1);
        // A preset this version does not know is the standard one.
        apply(&mut app, settings("nano"));
        assert_eq!(Preset::from_name("nano"), Preset::Standard);
    }

    fn settings_toml(toml: &str) -> ServerEvent {
        ServerEvent::SettingsReloaded {
            raw_toml: SecretText::new(toml.to_string()),
            sha256: "sha-tui".to_string(),
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        }
    }

    fn type_and_enter(app: &mut TuiApp, text: &str) {
        for c in text.chars() {
            press(app, ch(c, NONE));
        }
        press(app, (KeyCode::Enter, NONE));
    }

    fn draw_text(app: &TuiApp, width: u16, height: u16) -> (ratatui::buffer::Buffer, String) {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.render(frame)).expect("draw");
        let buf = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        (buf, out)
    }

    #[test]
    fn custom_tui_shortcuts_override_swap_and_settings_respects_text_entry() {
        let mut app = app_with("standard");
        apply(
            &mut app,
            settings_toml(
                "[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\nsessions = \"ctrl+p\"\nmodel_mode = \"ctrl+b\"\nsettings = \"f10\"\n",
            ),
        );
        assert!(app.shortcuts().problems().is_empty());
        assert_eq!(app.theme().preset(), crate::theme::ThemePreset::Ocean);

        // Old F1 no longer opens help; new F2 does.
        press(&mut app, (KeyCode::F(1), NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);
        press(&mut app, (KeyCode::F(2), NONE));
        assert!(matches!(app.active_modal(), ActiveModal::Help { .. }));
        press(&mut app, (KeyCode::F(2), NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);

        // Swapped Ctrl+P (sessions) and Ctrl+B (model_mode) work without conflict.
        let action = press(&mut app, ch('p', CTRL));
        assert_eq!(action, UiAction::SendCommand(ClientCommand::ListSessions));
        assert!(matches!(app.active_modal(), ActiveModal::Sessions { .. }));
        press(&mut app, (KeyCode::Esc, NONE));
        press(&mut app, ch('b', CTRL));
        assert!(matches!(app.active_modal(), ActiveModal::ModelMode { .. }));
        press(&mut app, (KeyCode::Esc, NONE));

        // Remapped settings shortcut opens and closes Settings, and does not hijack typing.
        press(&mut app, (KeyCode::F(10), NONE));
        assert_eq!(app.active_modal(), &ActiveModal::Settings);
        press(&mut app, (KeyCode::F(10), NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);

        apply(
            &mut app,
            settings_toml("[tui.shortcuts]\nsettings = \"ctrl+k\"\n"),
        );
        press(&mut app, ch('k', CTRL));
        assert_eq!(app.active_modal(), &ActiveModal::Settings);
        press(&mut app, ch('e', NONE));
        assert!(app.settings_takes_text());
        // While editing text, remapped Ctrl+K must not close the Settings modal.
        press(&mut app, ch('k', CTRL));
        assert_eq!(app.active_modal(), &ActiveModal::Settings);
        assert!(app.settings_takes_text());
    }

    #[test]
    fn conflicting_unknown_malformed_and_reserved_shortcuts_fall_back_safely() {
        let mut entries = BTreeMap::new();
        entries.insert("sessions".to_string(), "ctrl+p".to_string()); // collides with model_mode
        entries.insert("no_such_action".to_string(), "f4".to_string());
        entries.insert("help".to_string(), "x".to_string()); // bare letter
        entries.insert("rewind".to_string(), "ctrl+c".to_string()); // reserved
        entries.insert("queue".to_string(), "ctrl+s".to_string()); // reserved
        entries.insert("trust".to_string(), "ctrl+y".to_string()); // reserved
        entries.insert("handoff".to_string(), "ctrl+m".to_string()); // reserved
        entries.insert("diff_review".to_string(), "ctrl+i".to_string()); // reserved
        entries.insert("tool_tree".to_string(), "ctrl+[".to_string()); // reserved

        let shortcuts = TuiShortcuts::from_config(&entries);
        assert_eq!(shortcuts.problems().len(), 9, "{:?}", shortcuts.problems());
        for action in TuiShortcutAction::ALL {
            assert_eq!(
                shortcuts.label(action),
                action.default_binding().label(),
                "{action:?}"
            );
        }

        // Duplicate custom mappings: first reverts to default, second keeps the custom key.
        let mut dup = BTreeMap::new();
        dup.insert("handoff".to_string(), "ctrl+k".to_string());
        dup.insert("queue".to_string(), "ctrl+k".to_string());
        let dup_shortcuts = TuiShortcuts::from_config(&dup);
        assert_eq!(dup_shortcuts.problems().len(), 1);
        assert_eq!(
            dup_shortcuts.label(TuiShortcutAction::Handoff),
            TuiShortcutAction::Handoff.default_binding().label()
        );
        assert_eq!(dup_shortcuts.label(TuiShortcutAction::Queue), "Ctrl+K");
    }

    #[test]
    fn help_overlay_and_controls_bar_reflect_custom_theme_shortcuts_and_warnings() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            crate::theme::Theme::monochrome(),
        );
        apply(
            &mut app,
            ServerEvent::ReplayComplete {
                session_id: "s1".to_string(),
                last_seq: 0,
            },
        );
        apply(
            &mut app,
            settings_toml(
                "[keybindings]\npreset = \"vim\"\n\n[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\nsessions = \"ctrl+k\"\nhandoff = \"ctrl+p\"\n",
            ),
        );

        let (_, main_screen) = draw_text(&app, 80, 24);
        assert!(main_screen.contains("F2 /help"), "{main_screen}");
        assert!(main_screen.contains("Ctrl+K: sessions"), "{main_screen}");
        assert!(main_screen.contains("Ctrl+C: detach"), "{main_screen}");

        // Open help with remapped F2.
        press(&mut app, (KeyCode::F(2), NONE));
        let (_, help_screen) = draw_text(&app, 80, 32);
        assert!(help_screen.contains("F2 or /help"), "{help_screen}");
        assert!(help_screen.contains("Ctrl+K"), "{help_screen}");
        assert!(
            help_screen.contains("ocean (monochrome forced by NO_COLOR/TERM)"),
            "{help_screen}"
        );
        assert!(
            help_screen.contains("vim (j/k, Ctrl+D/U, g/G)"),
            "{help_screen}"
        );
        assert!(help_screen.contains("[WARN] handoff:"), "{help_screen}");
        for _ in 0..23 {
            app.modal_move_down();
        }
        let (_, scrolled_help) = draw_text(&app, 80, 32);
        assert!(scrolled_help.contains("/theme [name]"), "{scrolled_help}");
        assert!(scrolled_help.contains("/keys [reset]"), "{scrolled_help}");
    }

    #[test]
    fn slash_commands_and_settings_config_restore_tui_defaults() {
        let mut app = app_with("standard");
        apply(
            &mut app,
            settings_toml(
                "[keybindings]\npreset = \"vim\"\n\n[keybindings.bindings]\npalette = \"ctrl+shift+p\"\n\n[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\n",
            ),
        );
        app.take_commands();

        // /theme reset emits UpdateSettings resetting theme to default.
        type_and_enter(&mut app, "/theme reset");
        let cmds = app.take_commands();
        let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = cmds.first() else {
            panic!("{cmds:?}");
        };
        assert!(raw_toml.expose().contains("theme = \"default\""));
        assert!(raw_toml.expose().contains("palette = \"ctrl+shift+p\""));
        assert_eq!(app.theme().preset(), crate::theme::ThemePreset::Default);

        // /keys reset emits UpdateSettings clearing [tui.shortcuts].
        apply(
            &mut app,
            settings_toml("[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\n"),
        );
        app.take_commands();
        type_and_enter(&mut app, "/keys reset");
        let cmds = app.take_commands();
        let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = cmds.first() else {
            panic!("{cmds:?}");
        };
        assert!(!raw_toml.expose().contains("[tui.shortcuts]"));
        assert!(raw_toml.expose().contains("theme = \"ocean\""));
        assert_eq!(app.shortcuts().label(TuiShortcutAction::Help), "F1");

        // Settings Config tab: `t` cycles theme, `R` then `y` restores TUI defaults.
        apply(
            &mut app,
            settings_toml(
                "[keybindings.bindings]\npalette = \"ctrl+shift+p\"\n\n[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\n",
            ),
        );
        app.open_settings_modal(SettingsTab::Config);
        app.take_commands();
        press(&mut app, ch('t', NONE));
        let cmds = app.take_commands();
        let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = cmds.first() else {
            panic!("{cmds:?}");
        };
        assert!(raw_toml.expose().contains("theme = \"forest\""));

        press(&mut app, ch('R', SHIFT));
        let (_, confirm_screen) = draw_text(&app, 80, 24);
        assert!(
            confirm_screen.contains("Restore default TUI theme and shortcuts? y / n"),
            "{confirm_screen}"
        );
        press(&mut app, ch('y', NONE));
        let cmds = app.take_commands();
        let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = cmds.first() else {
            panic!("{cmds:?}");
        };
        let saved = raw_toml.expose().to_string();
        assert!(saved.contains("theme = \"default\""));
        assert!(!saved.contains("[tui.shortcuts]"));
        assert!(saved.contains("palette = \"ctrl+shift+p\""));

        // Reloading the saved TOML reverts both theme and shortcuts live.
        apply(&mut app, settings_toml(&saved));
        assert_eq!(app.theme().preset(), crate::theme::ThemePreset::Default);
        assert_eq!(app.shortcuts().label(TuiShortcutAction::Help), "F1");
    }

    #[test]
    fn small_monochrome_viewport_preserves_zero_colors_typing_and_custom_shortcuts() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            crate::theme::Theme::monochrome(),
        );
        apply(
            &mut app,
            ServerEvent::ReplayComplete {
                session_id: "s1".to_string(),
                last_seq: 0,
            },
        );
        apply(
            &mut app,
            settings_toml("[tui]\ntheme = \"ocean\"\n\n[tui.shortcuts]\nhelp = \"f2\"\n"),
        );

        // Composer typing for q and ? remains intact.
        press(&mut app, ch('q', NONE));
        press(&mut app, ch('?', NONE));
        assert_eq!(app.input(), "q?");

        // Remapped F2 opens help; small viewports emit zero explicit ANSI colors.
        press(&mut app, (KeyCode::F(2), NONE));
        assert!(matches!(app.active_modal(), ActiveModal::Help { .. }));
        for (w, h) in [(40, 10), (30, 8)] {
            let (buf, text) = draw_text(&app, w, h);
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    let cell = &buf[(x, y)];
                    assert_eq!(
                        cell.fg,
                        ratatui::style::Color::Reset,
                        "{w}x{h} ({x},{y}) fg={:?}",
                        cell.fg
                    );
                    assert_eq!(
                        cell.bg,
                        ratatui::style::Color::Reset,
                        "{w}x{h} ({x},{y}) bg={:?}",
                        cell.bg
                    );
                }
            }
            assert!(text.contains("Ctrl+C"), "{w}x{h}:\n{text}");
        }

        // Ctrl+C still detaches.
        assert_eq!(press(&mut app, ch('c', CTRL)), UiAction::Quit);
    }
}
