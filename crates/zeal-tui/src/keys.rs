//! Keys of the `[keybindings] preset` that move in lists and drawers.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
}
