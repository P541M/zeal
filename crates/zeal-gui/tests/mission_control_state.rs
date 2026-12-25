use zeal_gui::actions::{
    PendingConfirmation, apply_palette_action, compute_pane_widths, compute_terminal_grid,
    sanitize_single_line, sanitize_untrusted_text,
};
use zeal_gui::palette::PaletteAction;
use zeal_gui::right_pane::{RightPaneTab, build_terminal_input_command};
use zeal_gui::state::GuiState;
use zeal_protocol::{
    AutonomyMode, BackendKind, CheckpointKind, CheckpointSummary, ClientCommand,
    CrossReviewSummary, DiffHunk, DiffLine, DiffLineKind, EventEnvelope, FileDiff, FileDiffStatus,
    ProviderHealthEntry, ProviderHealthStatus, ReviewFinding, ReviewSeverity, ServerEvent,
    SessionSummary, SubagentSummary, TaskIsolation, TaskStatus, TaskSummary, WorkspaceFileEntry,
};

fn env(session_id: &str, seq: u64, event: ServerEvent) -> EventEnvelope {
    EventEnvelope {
        session_id: session_id.to_string(),
        seq,
        event,
    }
}

fn global_env(event: ServerEvent) -> EventEnvelope {
    env("", 0, event)
}

fn sample_diff_files(hunk1_id: &str, hunk2_id: &str) -> Vec<FileDiff> {
    vec![FileDiff {
        path: "src/lib.rs".to_string(),
        status: FileDiffStatus::Modified,
        hunks: vec![
            DiffHunk {
                id: hunk1_id.to_string(),
                old_start: 10,
                old_lines: 2,
                new_start: 10,
                new_lines: 3,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        content: "fn alpha() {".to_string(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Remove,
                        content: "    old_call();".to_string(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        content: "    new_call();".to_string(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        content: "    extra_call();".to_string(),
                    },
                ],
            },
            DiffHunk {
                id: hunk2_id.to_string(),
                old_start: 40,
                old_lines: 1,
                new_start: 41,
                new_lines: 2,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        content: "fn beta() {".to_string(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        content: "    beta_call();".to_string(),
                    },
                ],
            },
        ],
    }]
}

#[test]
fn diff_panel_maps_inline_review_findings_and_builds_selective_apply() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    let files = sample_diff_files("h1", "h2");
    let diff = |files: Vec<FileDiff>| {
        global_env(ServerEvent::DiffUpdated {
            worktree_id: "wt-1".to_string(),
            files,
        })
    };
    // Nobody asked for this one, so it belongs to a session that was left.
    state.apply_event(diff(files.clone()));
    assert_eq!(state.right_pane.diffs.build_apply_command(), None);
    let request = Some("wt-1".to_string());
    state.right_pane.diffs.expect_worktree(request.clone());
    state.apply_event(diff(files.clone()));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::CrossReviewCompleted {
            review: CrossReviewSummary {
                id: "rev-1".to_string(),
                session_id: "s1".to_string(),
                worktree_id: "wt-1".to_string(),
                author_backend: BackendKind::Claude,
                reviewer_backend: BackendKind::Codex,
                status: "completed".to_string(),
                findings: vec![
                    ReviewFinding {
                        file: "src/lib.rs".to_string(),
                        line: Some(12), // inside hunk 1 (NEW lines 10, 11, 12)
                        severity: ReviewSeverity::Warning,
                        comment: "check extra_call error".to_string(),
                    },
                    ReviewFinding {
                        file: "src/lib.rs".to_string(),
                        line: None,
                        severity: ReviewSeverity::Info,
                        comment: "file-level note".to_string(),
                    },
                    ReviewFinding {
                        file: "src/lib.rs".to_string(),
                        line: Some(999), // out-of-hunk line goes to file
                        severity: ReviewSeverity::Critical,
                        comment: "out-of-hunk issue".to_string(),
                    },
                    ReviewFinding {
                        file: "src/unknown.rs".to_string(),
                        line: Some(5),
                        severity: ReviewSeverity::Warning,
                        comment: "unknown file issue".to_string(),
                    },
                ],
                created_at: 1_760_000_000,
            },
        },
    ));

    let diffs = &state.right_pane.diffs;
    let h1 = &diffs.files[0].hunks[0];
    let h2 = &diffs.files[0].hunks[1];

    let h1_findings = diffs.findings_for_hunk("src/lib.rs", h1);
    assert_eq!(h1_findings.len(), 1);
    assert_eq!(h1_findings[0].comment, "check extra_call error");
    assert!(diffs.findings_for_hunk("src/lib.rs", h2).is_empty());

    let file_findings = diffs.findings_for_file("src/lib.rs");
    assert_eq!(file_findings.len(), 2);
    assert!(file_findings.iter().any(|f| f.comment == "file-level note"));
    assert!(
        file_findings
            .iter()
            .any(|f| f.comment == "out-of-hunk issue")
    );

    let unknown_findings = diffs.findings_for_unknown_files();
    assert_eq!(unknown_findings.len(), 1);
    assert_eq!(unknown_findings[0].comment, "unknown file issue");

    // Toggle hunk 2 off -> apply command includes only hunk 1.
    state.right_pane.diffs.toggle_hunk("h2");
    assert_eq!(
        state.right_pane.diffs.build_apply_command(),
        Some(ClientCommand::ApplyWorktreeHunks {
            worktree_id: "wt-1".to_string(),
            selected_hunk_ids: vec!["h1".to_string()],
        })
    );

    // Re-receiving an unchanged diff keeps the current selection.
    state.apply_event(global_env(ServerEvent::DiffUpdated {
        worktree_id: "wt-1".to_string(),
        files: files.clone(),
    }));
    assert!(state.right_pane.diffs.is_hunk_accepted("h1"));
    assert!(!state.right_pane.diffs.is_hunk_accepted("h2"));

    // Deselecting all hunks must NOT build an apply command.
    state.right_pane.diffs.toggle_hunk("h1");
    assert_eq!(state.right_pane.diffs.build_apply_command(), None);

    // A refresh accepts nothing that the user rejected or has not seen.
    state.right_pane.diffs.toggle_hunk("h1");
    state.right_pane.diffs.expect_worktree(request);
    state.apply_event(diff(sample_diff_files("h1", "h2-v2")));
    assert!(state.right_pane.diffs.is_hunk_accepted("h1"));
    assert!(!state.right_pane.diffs.is_hunk_accepted("h2-v2"));

    // Late diff for a worktree the user has already left is ignored.
    state
        .right_pane
        .diffs
        .expect_worktree(Some("wt-2".to_string()));
    state.apply_event(global_env(ServerEvent::DiffUpdated {
        worktree_id: "wt-1".to_string(),
        files,
    }));
    assert_ne!(state.right_pane.diffs.worktree_id.as_deref(), Some("wt-1"));
}

#[test]
fn file_viewer_formats_line_range_mention_for_main_and_side_chat() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    state.right_pane.files.expect_dir(None);
    state.apply_event(global_env(ServerEvent::WorkspaceFileList {
        session_id: "s1".to_string(),
        path: None,
        entries: vec![WorkspaceFileEntry {
            path: "crates/zeal-gui/src/state.rs".to_string(),
            is_dir: false,
            size_bytes: Some(1234),
        }],
    }));
    assert_eq!(state.right_pane.files.entries.len(), 1);

    state
        .right_pane
        .files
        .expect_file("crates/zeal-gui/src/state.rs".to_string());
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "crates/zeal-gui/src/state.rs".to_string(),
        start_line: 1,
        total_lines: 100,
        truncated: false,
        content: "line1\nline2\n".to_string(),
    }));

    state.right_pane.files.select_lines(12, 25);
    assert_eq!(
        state
            .right_pane
            .files
            .format_line_range_mention()
            .as_deref(),
        Some("@crates/zeal-gui/src/state.rs:12-25")
    );

    // Single line has no range hyphen
    state.right_pane.files.select_lines(12, 12);
    assert_eq!(
        state
            .right_pane
            .files
            .format_line_range_mention()
            .as_deref(),
        Some("@crates/zeal-gui/src/state.rs:12")
    );

    // Path with spaces uses quoted mention syntax readable by zeal-plugins/zeal-core
    state
        .right_pane
        .files
        .expect_file("docs/my notes.md".to_string());
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "docs/my notes.md".to_string(),
        start_line: 1,
        total_lines: 20,
        truncated: false,
        content: "hello\n".to_string(),
    }));
    state.right_pane.files.select_lines(3, 7);
    assert_eq!(
        state
            .right_pane
            .files
            .format_line_range_mention()
            .as_deref(),
        Some("@\"docs/my notes.md\":3-7")
    );
    state.right_pane.files.select_lines(3, 3);
    assert_eq!(
        state
            .right_pane
            .files
            .format_line_range_mention()
            .as_deref(),
        Some("@\"docs/my notes.md\":3")
    );

    // Late response for a file the user already left is ignored
    state.right_pane.files.expect_file("src/new.rs".to_string());
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "src/stale.rs".to_string(),
        start_line: 1,
        total_lines: 5,
        truncated: false,
        content: "stale".to_string(),
    }));
    assert_ne!(
        state.right_pane.files.open_path.as_deref(),
        Some("src/stale.rs")
    );
}

#[test]
fn side_chat_checkpoints_and_left_pane_track_live_events() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    // Side Chat question -> streaming -> answer -> promoted
    state.apply_event(env(
        "s1",
        10,
        ServerEvent::SideChatQuestion {
            content: "What does apply_event do?".to_string(),
            fresh: false,
        },
    ));
    assert!(state.right_pane.side_chat.is_streaming());
    assert_eq!(state.right_pane.side_chat.entries.len(), 1);

    state.apply_event(env(
        "s1",
        11,
        ServerEvent::SideChatAnswer {
            question_seq: 10,
            content: "It reduces ServerEvents deterministically.".to_string(),
            error: None,
        },
    ));
    assert!(!state.right_pane.side_chat.is_streaming());
    assert_eq!(
        state.right_pane.side_chat.entries[0].answer,
        Some(Ok("It reduces ServerEvents deterministically.".to_string()))
    );

    state.apply_event(env(
        "s1",
        12,
        ServerEvent::SideChatPromoted { question_seq: 10 },
    ));
    assert!(state.right_pane.side_chat.entries[0].promoted);

    // Checkpoints
    state.apply_event(global_env(ServerEvent::CheckpointList {
        session_id: "s1".to_string(),
        checkpoints: vec![CheckpointSummary {
            checkpoint_id: "cp-1".to_string(),
            kind: CheckpointKind::Turn,
            summary: "Before refactor".to_string(),
            created_at: 1_760_000_000,
            skipped_files: 0,
        }],
    }));
    assert_eq!(state.right_pane.checkpoints.checkpoints.len(), 1);

    state.apply_event(env(
        "s1",
        13,
        ServerEvent::CheckpointRestored {
            checkpoint_id: "cp-1".to_string(),
            safety_checkpoint_id: "cp-safety".to_string(),
            restored_files: 3,
            deleted_files: 1,
            skipped: Vec::new(),
        },
    ));
    assert!(state.right_pane.checkpoints.last_restore_report.is_some());

    // Left Pane: tasks, subagents, provider health, workspace grouping
    state.apply_event(global_env(ServerEvent::TaskQueueUpdated {
        tasks: vec![TaskSummary {
            id: "task-1".to_string(),
            workspace_root: "E:\\repo".to_string(),
            prompt: "run tests".to_string(),
            backend: Some(BackendKind::Codex),
            acp_agent: None,
            isolation: TaskIsolation::Worktree,
            autonomy_mode: AutonomyMode::AutoWorkspace,
            status: TaskStatus::Running,
            session_id: Some("s1".to_string()),
            worktree_id: Some("wt-1".to_string()),
            error: None,
            created_at: 1_760_000_000,
            finished_at: None,
        }],
    }));
    assert_eq!(state.left_pane.tasks.len(), 1);

    state.apply_event(global_env(ServerEvent::SubagentUpdated {
        agent: SubagentSummary {
            agent_id: "agent-1".to_string(),
            parent_agent_id: None,
            session_id: "s1".to_string(),
            backend: BackendKind::Claude,
            worktree_id: None,
            branch: None,
            autonomy_mode: AutonomyMode::Supervised,
            status: "running".to_string(),
        },
    }));
    assert_eq!(state.left_pane.subagents.len(), 1);

    state.apply_event(global_env(ServerEvent::ProviderHealthUpdated {
        providers: vec![ProviderHealthEntry {
            backend: BackendKind::Claude,
            acp_agent: None,
            status: ProviderHealthStatus::Ready,
            last_checked_at: 1_760_000_000,
        }],
    }));
    assert_eq!(state.left_pane.providers.len(), 1);

    let sessions = vec![
        SessionSummary {
            session_id: "s1".to_string(),
            title: "First".to_string(),
            workspace_root: "E:\\repo-a".to_string(),
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            autonomy_mode: AutonomyMode::Supervised,
            created_at: 100,
        },
        SessionSummary {
            session_id: "s2".to_string(),
            title: "Second".to_string(),
            workspace_root: "E:\\repo-b".to_string(),
            active_backend: BackendKind::Codex,
            model: None,
            acp_agent: None,
            autonomy_mode: AutonomyMode::Plan,
            created_at: 200,
        },
    ];
    let grouped = state.left_pane.sessions_by_workspace(&sessions);
    assert_eq!(grouped.len(), 2);
}

#[test]
fn terminal_events_route_per_session_and_reset_on_reopen() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state.right_pane.open_terminal("s1", 10, 40);

    // TerminalOutput arrives with empty envelope session_id and seq 0
    state.apply_event(global_env(ServerEvent::TerminalOutput {
        session_id: "s1".to_string(),
        terminal_id: 1,
        output_seq: 1,
        data: "hello s1\r\n".to_string(),
    }));
    state.apply_event(global_env(ServerEvent::TerminalOutput {
        session_id: "s2".to_string(),
        terminal_id: 1,
        output_seq: 1,
        data: "hello s2\r\n".to_string(),
    }));

    let s1_lines = state
        .active_terminal()
        .expect("s1 terminal")
        .visible_lines();
    assert_eq!(s1_lines[0], "hello s1");
    let s2_lines = state
        .right_pane
        .terminal_for_session("s2")
        .expect("s2 terminal")
        .visible_lines();
    assert_eq!(s2_lines[0], "hello s2");

    state.apply_event(global_env(ServerEvent::TerminalExited {
        session_id: "s1".to_string(),
        terminal_id: 1,
        exit_code: Some(0),
    }));
    assert_eq!(state.active_terminal().expect("s1").exited(), Some(0));
    assert!(
        !state
            .right_pane
            .terminal_for_session("s2")
            .expect("s2")
            .is_exited()
    );

    // Reopening a running terminal resets its screen for the fresh tail output
    state.right_pane.open_terminal("s1", 10, 40);
    assert!(!state.active_terminal().expect("s1").is_exited());
    assert_eq!(state.active_terminal().expect("s1").visible_lines()[0], "");

    // Single helper constructs RunTerminalInput
    let cmd = build_terminal_input_command("s1".to_string(), "ls\r".to_string());
    assert!(matches!(
        cmd,
        ClientCommand::RunTerminalInput { ref session_id, .. } if session_id == "s1"
    ));
}

#[test]
fn terminal_screens_show_every_output_once_and_ignore_earlier_terminals() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state.right_pane.open_terminal("s1", 10, 40);
    let started = |terminal_id, output_seq, tail: &str| {
        global_env(ServerEvent::TerminalStarted {
            session_id: "s1".to_string(),
            terminal_id,
            output_seq,
            tail: tail.to_string(),
        })
    };
    let output = |terminal_id, output_seq, data: &str| {
        global_env(ServerEvent::TerminalOutput {
            session_id: "s1".to_string(),
            terminal_id,
            output_seq,
            data: data.to_string(),
        })
    };
    let exited = |terminal_id| {
        global_env(ServerEvent::TerminalExited {
            session_id: "s1".to_string(),
            terminal_id,
            exit_code: Some(1),
        })
    };
    let first_line = |state: &GuiState| {
        let screen = state.active_terminal().expect("terminal");
        assert_eq!(screen.size(), (10, 40));
        screen.visible_lines()[0].clone()
    };

    // Output 2 was still on its way when the terminal was opened again.
    state.apply_event(started(5, 2, "ab"));
    state.apply_event(output(5, 2, "b"));
    state.apply_event(output(5, 3, "c"));
    assert_eq!(first_line(&state), "abc");

    // A new terminal starts before the last events of the old one arrive.
    state.apply_event(started(6, 0, ""));
    state.apply_event(output(5, 4, "old"));
    state.apply_event(exited(5));
    state.apply_event(output(6, 1, "new"));
    assert_eq!(first_line(&state), "new");
    assert!(!state.active_terminal().expect("terminal").is_exited());

    state.apply_event(exited(6));
    assert!(state.active_terminal().expect("terminal").is_exited());
    // Another client opened a terminal.
    state.apply_event(output(7, 1, "other"));
    assert_eq!(first_line(&state), "other");
    assert!(!state.active_terminal().expect("terminal").is_exited());
}

#[test]
fn other_session_events_and_session_switch_never_leak_stale_pane_data() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    state.apply_event(env(
        "s1",
        1,
        ServerEvent::SideChatQuestion {
            content: "s1 question".to_string(),
            fresh: false,
        },
    ));
    state.apply_event(global_env(ServerEvent::WorkspaceFileList {
        session_id: "s1".to_string(),
        path: None,
        entries: vec![WorkspaceFileEntry {
            path: "a.rs".to_string(),
            is_dir: false,
            size_bytes: Some(10),
        }],
    }));

    // Events for another session must not mutate active session's panes
    state.apply_event(env(
        "s2",
        1,
        ServerEvent::SideChatQuestion {
            content: "s2 question".to_string(),
            fresh: false,
        },
    ));
    state.apply_event(global_env(ServerEvent::WorkspaceFileList {
        session_id: "s2".to_string(),
        path: None,
        entries: vec![WorkspaceFileEntry {
            path: "b.rs".to_string(),
            is_dir: false,
            size_bytes: Some(20),
        }],
    }));
    state.apply_event(global_env(ServerEvent::CheckpointList {
        session_id: "s2".to_string(),
        checkpoints: vec![CheckpointSummary {
            checkpoint_id: "cp-s2".to_string(),
            kind: CheckpointKind::Turn,
            summary: "s2".to_string(),
            created_at: 1,
            skipped_files: 0,
        }],
    }));

    assert_eq!(state.right_pane.side_chat.entries.len(), 1);
    assert_eq!(
        state.right_pane.side_chat.entries[0].question,
        "s1 question"
    );
    assert_eq!(state.right_pane.files.entries.len(), 1);
    assert_eq!(state.right_pane.files.entries[0].path, "a.rs");
    assert!(state.right_pane.checkpoints.checkpoints.is_empty());

    // Switching sessions clears previous session's right-pane views
    state.select_session("s2".to_string());
    assert!(state.right_pane.side_chat.entries.is_empty());
    assert!(state.right_pane.files.entries.is_empty());
    assert!(state.right_pane.diffs.files.is_empty());
    assert!(state.right_pane.checkpoints.checkpoints.is_empty());
}

#[test]
fn focus_mode_and_palette_actions_toggle_panes_and_tabs() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    // Open Left Pane via palette -> emits ListSessions, ListTasks, CheckProviderHealth
    let left_dispatch = apply_palette_action(&mut state, PaletteAction::ToggleLeftPane, 24, 80);
    assert!(state.left_pane_open);
    assert!(
        left_dispatch
            .commands
            .iter()
            .any(|c| matches!(c, ClientCommand::ListTasks))
    );
    assert!(
        left_dispatch
            .commands
            .iter()
            .any(|c| matches!(c, ClientCommand::CheckProviderHealth))
    );

    // Open Checkpoints tab via palette -> opens Right Pane, selects Checkpoints, emits ListCheckpoints
    let cp_dispatch = apply_palette_action(&mut state, PaletteAction::OpenCheckpoints, 24, 80);
    assert!(state.right_pane_open);
    assert_eq!(state.right_pane.active_tab, RightPaneTab::Checkpoints);
    assert!(
        cp_dispatch.commands.iter().any(
            |c| matches!(c, ClientCommand::ListCheckpoints { session_id } if session_id == "s1")
        )
    );

    // Toggle Focus Mode collapses both panes and remembers (true, true)
    let _ = apply_palette_action(&mut state, PaletteAction::ToggleFocusMode, 24, 80);
    assert!(state.is_focus_mode());
    assert!(!state.left_pane_open && !state.right_pane_open);

    // Toggling Focus Mode again restores both panes
    let _ = apply_palette_action(&mut state, PaletteAction::ToggleFocusMode, 24, 80);
    assert!(state.left_pane_open && state.right_pane_open);

    // Open Terminal via palette starts terminal and requests focus
    let term_dispatch = apply_palette_action(&mut state, PaletteAction::OpenTerminal, 24, 80);
    assert_eq!(state.right_pane.active_tab, RightPaneTab::Terminal);
    assert!(term_dispatch.focus_terminal);
    assert!(term_dispatch.commands.iter().any(|c| matches!(
        c,
        ClientCommand::StartTerminal {
            session_id,
            cols: 80,
            rows: 24
        } if session_id == "s1"
    )));

    // OpenFile via palette switches to Files tab and sends ReadWorkspaceFile
    let file_dispatch = apply_palette_action(
        &mut state,
        PaletteAction::OpenFile("src/main.rs".to_string()),
        24,
        80,
    );
    assert_eq!(state.right_pane.active_tab, RightPaneTab::Files);
    assert!(file_dispatch.commands.iter().any(|c| matches!(
        c,
        ClientCommand::ReadWorkspaceFile {
            session_id,
            path,
            ..
        } if session_id == "s1" && path == "src/main.rs"
    )));
}

#[test]
fn destructive_actions_require_confirmation_and_block_double_trigger() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    state.request_confirmation(PendingConfirmation::RewindCheckpoint {
        session_id: "s1".to_string(),
        checkpoint_id: "cp-1".to_string(),
        summary: "Before edit".to_string(),
    });
    assert!(state.pending_confirmation.is_some());

    // First confirm emits command and marks action in-flight
    let cmd1 = state.confirm_pending_action();
    assert_eq!(
        cmd1,
        Some(ClientCommand::RestoreCheckpoint {
            session_id: "s1".to_string(),
            checkpoint_id: "cp-1".to_string(),
        })
    );
    assert!(state.action_in_flight);

    // Second confirm or new request while in-flight is blocked
    assert_eq!(state.confirm_pending_action(), None);
    state.request_confirmation(PendingConfirmation::DiscardWorktree {
        worktree_id: "wt-1".to_string(),
    });
    assert!(state.pending_confirmation.is_none());

    // Rejection clears in-flight lock and exposes reason
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "pre_merge hook failed".to_string(),
    }));
    assert!(!state.action_in_flight);
    assert_eq!(
        state.status_message.as_deref(),
        Some("Rejected: pre_merge hook failed")
    );
}

#[test]
fn untrusted_text_sanitizer_and_responsive_layout_math() {
    let raw = "ok\u{202E}evil\x07\x1b[31m\nnext\tcol";
    let clean = sanitize_untrusted_text(raw);
    assert!(!clean.contains('\u{202E}'));
    assert!(!clean.contains('\x07'));
    assert!(!clean.contains('\x1b'));
    assert!(clean.contains('\n'));
    assert!(clean.contains('\t'));

    let one_line = sanitize_single_line("hello\nworld\u{202E}!");
    assert_eq!(one_line, "hello world!");

    // At 900px with both panes open, center canvas still keeps >= 360px
    let (left, right) = compute_pane_widths(900.0, true, true);
    assert!(left >= 180.0);
    assert!(right >= 240.0);
    assert!(900.0 - left - right >= 360.0);

    // Terminal grid sizing from pane pixels and monospace font metrics
    let (rows, cols) = compute_terminal_grid(400.0, 320.0, 8.0, 16.0);
    assert_eq!((rows, cols), (20, 50));
    let (min_r, min_c) = compute_terminal_grid(0.0, 0.0, 8.0, 16.0);
    assert!(min_r >= 2 && min_c >= 2);
}
