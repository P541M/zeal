use zeal_core::config::FilesConfig;
use zeal_gui::actions::{
    InputFocus, KeyTarget, PendingConfirmation, apply_palette_action, commands_for_right_tab,
    commands_for_session, compute_pane_widths, compute_terminal_grid, sanitize_single_line,
    sanitize_untrusted_text,
};
use zeal_gui::palette::PaletteAction;
use zeal_gui::right_pane::{
    DiffPanelState, FILE_PAGE_LINES, MAX_AUTO_EXPANDED_FILES, MAX_HIGHLIGHT_LINE_BYTES,
    ReviewNoteTone, ReviewRow, RightPaneTab, anchored_review_scroll_index,
    build_terminal_input_command, file_diff_line_counts, numbered_lines,
    selected_diff_lines_mention, selected_diff_lines_text, should_highlight_diff_line,
    whole_diff_text,
};
use zeal_gui::state::{AttachedFile, ChatBlock, GuiState, PendingWorktreePrompt};
use zeal_protocol::{
    AutonomyMode, BackendKind, ChangeAttribution, ChangeFileKind, ChangeUnavailableReason,
    CheckoutMode, CheckpointKind, CheckpointSummary, ClientCommand, CrossReviewSummary, DiffHunk,
    DiffLine, DiffLineKind, EventEnvelope, FileDiff, FileDiffStatus, MentionSuggestion,
    MentionSuggestionKind, ProviderHealthEntry, ProviderHealthStatus, ReviewFinding,
    ReviewSeverity, ServerEvent, SessionChangeEntry, SessionChangesStatus, SessionCheckoutIdentity,
    SessionSummary, SubagentSummary, TaskIsolation, TaskStatus, TaskSummary, WorkspaceFileEntry,
    WorktreeStatus, WorktreeSummary,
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
    assert_eq!(state.right_pane.active_diffs().build_apply_command(), None);
    let request = Some("wt-1".to_string());
    state
        .right_pane
        .active_diffs_mut()
        .expect_worktree(request.clone());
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

    let diffs = state.right_pane.active_diffs();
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
    state.right_pane.active_diffs_mut().toggle_hunk("h2");
    assert_eq!(
        state.right_pane.active_diffs().build_apply_command(),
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
    assert!(state.right_pane.active_diffs().is_hunk_accepted("h1"));
    assert!(!state.right_pane.active_diffs().is_hunk_accepted("h2"));

    // Deselecting all hunks must NOT build an apply command.
    state.right_pane.active_diffs_mut().toggle_hunk("h1");
    assert_eq!(state.right_pane.active_diffs().build_apply_command(), None);

    // A refresh accepts nothing that the user rejected or has not seen.
    state.right_pane.active_diffs_mut().toggle_hunk("h1");
    state.right_pane.active_diffs_mut().expect_worktree(request);
    state.apply_event(diff(sample_diff_files("h1", "h2-v2")));
    assert!(state.right_pane.active_diffs().is_hunk_accepted("h1"));
    assert!(!state.right_pane.active_diffs().is_hunk_accepted("h2-v2"));

    // Late diff for a worktree the user has already left is ignored.
    state
        .right_pane
        .active_diffs_mut()
        .expect_worktree(Some("wt-2".to_string()));
    state.apply_event(global_env(ServerEvent::DiffUpdated {
        worktree_id: "wt-1".to_string(),
        files,
    }));
    assert_ne!(
        state.right_pane.active_diffs().worktree_id.as_deref(),
        Some("wt-1")
    );
}

#[test]
fn late_checkout_reply() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("A".to_string());
    let first_cmd = state.request_changes(None);
    let ClientCommand::GetSessionChanges {
        session_id: sid1,
        generation: gen1,
        ..
    } = first_cmd
    else {
        panic!("expected GetSessionChanges, got {first_cmd:?}");
    };
    assert_eq!(sid1, "A");

    // Switch A -> B -> A.
    state.select_session("B".to_string());
    state.select_session("A".to_string());
    let fresh_cmd = state.request_changes(None);
    let ClientCommand::GetSessionChanges {
        session_id: sid2,
        generation: gen2,
        ..
    } = fresh_cmd
    else {
        panic!("expected GetSessionChanges, got {fresh_cmd:?}");
    };
    assert_eq!(sid2, "A");
    assert_ne!(gen1, gen2);

    let entry = SessionChangeEntry {
        path: "src/main.rs".to_string(),
        old_path: None,
        kind: ChangeFileKind::Modified,
        untracked: false,
        index_only: false,
        added_lines: Some(3),
        removed_lines: Some(1),
        unavailable: None,
        attribution: ChangeAttribution::ChangedDuringSession,
    };

    // Deliver fresh reply first, then the late reply from the first A visit.
    state.apply_event(global_env(ServerEvent::SessionChanges {
        session_id: "A".to_string(),
        generation: gen2,
        checkout: SessionCheckoutIdentity {
            mode: CheckoutMode::Local,
            worktree_id: None,
            path: Some("E:\\repo".to_string()),
            branch: Some("fresh".to_string()),
            base_oid: Some("1111111".to_string()),
            unborn: false,
            baseline_known: true,
        },
        status: SessionChangesStatus::Summary {
            files: vec![entry.clone()],
            partial: false,
        },
    }));
    state.apply_event(global_env(ServerEvent::SessionChanges {
        session_id: "A".to_string(),
        generation: gen1,
        checkout: SessionCheckoutIdentity {
            mode: CheckoutMode::Local,
            worktree_id: None,
            path: Some("E:\\repo".to_string()),
            branch: Some("stale".to_string()),
            base_oid: Some("0000000".to_string()),
            unborn: false,
            baseline_known: false,
        },
        status: SessionChangesStatus::Summary {
            files: vec![entry],
            partial: false,
        },
    }));

    let visible_branch = state
        .right_pane
        .active_diffs()
        .visible_branch()
        .expect("visible branch");
    let apply_command = state.right_pane.active_diffs().build_apply_command();
    assert_eq!(visible_branch, "fresh");
    assert!(
        apply_command.is_none(),
        "Local mode must never build apply command"
    );

    // Verify net_change_totals excludes index_only entries and index_only_count counts them.
    let index_only_entry = SessionChangeEntry {
        path: "src/staged.rs".to_string(),
        old_path: None,
        kind: ChangeFileKind::Modified,
        untracked: false,
        index_only: true,
        added_lines: Some(10),
        removed_lines: Some(5),
        unavailable: None,
        attribution: ChangeAttribution::OriginUnknown,
    };
    let net_entry = SessionChangeEntry {
        path: "src/main.rs".to_string(),
        old_path: None,
        kind: ChangeFileKind::Modified,
        untracked: false,
        index_only: false,
        added_lines: Some(3),
        removed_lines: Some(1),
        unavailable: None,
        attribution: ChangeAttribution::ChangedDuringSession,
    };
    let totals_cmd = state.request_changes(None);
    let ClientCommand::GetSessionChanges {
        generation: gen3, ..
    } = totals_cmd
    else {
        panic!("expected GetSessionChanges");
    };
    state.apply_event(global_env(ServerEvent::SessionChanges {
        session_id: "A".to_string(),
        generation: gen3,
        checkout: SessionCheckoutIdentity {
            mode: CheckoutMode::Local,
            worktree_id: None,
            path: Some("E:\\repo".to_string()),
            branch: Some("fresh".to_string()),
            base_oid: Some("1111111".to_string()),
            unborn: false,
            baseline_known: true,
        },
        status: SessionChangesStatus::Summary {
            files: vec![net_entry, index_only_entry],
            partial: false,
        },
    }));
    assert_eq!(
        state.right_pane.active_diffs().net_change_totals(),
        Some((1, 3, 1))
    );
    assert_eq!(state.right_pane.active_diffs().index_only_count(), 1);
}

#[test]
fn file_viewer_formats_line_range_mention_for_main_and_side_chat() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    state.right_pane.active_files_mut().expect_dir(None);
    state.apply_event(global_env(ServerEvent::WorkspaceFileList {
        session_id: "s1".to_string(),
        path: None,
        entries: vec![WorkspaceFileEntry {
            path: "crates/zeal-gui/src/state.rs".to_string(),
            is_dir: false,
            size_bytes: Some(1234),
        }],
        request_id: None,
    }));
    assert_eq!(state.right_pane.active_files().entries.len(), 1);

    state
        .right_pane
        .active_files_mut()
        .expect_file("crates/zeal-gui/src/state.rs".to_string());
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "crates/zeal-gui/src/state.rs".to_string(),
        start_line: 1,
        total_lines: 100,
        truncated: false,
        content: "line1\nline2\n".to_string(),
        request_id: None,
    }));

    state.right_pane.active_files_mut().select_lines(12, 25);
    assert_eq!(
        state
            .right_pane
            .active_files()
            .format_line_range_mention()
            .as_deref(),
        Some("@crates/zeal-gui/src/state.rs:12-25")
    );

    // Single line has no range hyphen
    state.right_pane.active_files_mut().select_lines(12, 12);
    assert_eq!(
        state
            .right_pane
            .active_files()
            .format_line_range_mention()
            .as_deref(),
        Some("@crates/zeal-gui/src/state.rs:12")
    );

    // Path with spaces uses quoted mention syntax readable by zeal-plugins/zeal-core
    state
        .right_pane
        .active_files_mut()
        .expect_file("docs/my notes.md".to_string());
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "docs/my notes.md".to_string(),
        start_line: 1,
        total_lines: 20,
        truncated: false,
        content: "hello\n".to_string(),
        request_id: None,
    }));
    state.right_pane.active_files_mut().select_lines(3, 7);
    assert_eq!(
        state
            .right_pane
            .active_files()
            .format_line_range_mention()
            .as_deref(),
        Some("@\"docs/my notes.md\":3-7")
    );
    state.right_pane.active_files_mut().select_lines(3, 3);
    assert_eq!(
        state
            .right_pane
            .active_files()
            .format_line_range_mention()
            .as_deref(),
        Some("@\"docs/my notes.md\":3")
    );

    // Late response for a file the user already left is ignored
    state
        .right_pane
        .active_files_mut()
        .expect_file("src/new.rs".to_string());
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "src/stale.rs".to_string(),
        start_line: 1,
        total_lines: 5,
        truncated: false,
        content: "stale".to_string(),
        request_id: None,
    }));
    assert_ne!(
        state.right_pane.active_files().open_path.as_deref(),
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
            thread_id: None,
            quote: None,
            target: None,
        },
    ));
    assert!(state.right_pane.active_side().is_streaming());
    assert_eq!(state.right_pane.active_side().entries.len(), 1);

    state.apply_event(env(
        "s1",
        11,
        ServerEvent::SideChatAnswer {
            question_seq: 10,
            content: "It reduces ServerEvents deterministically.".to_string(),
            error: None,
        },
    ));
    assert!(!state.right_pane.active_side().is_streaming());
    assert_eq!(
        state.right_pane.active_side().entries[0].answer,
        Some(Ok("It reduces ServerEvents deterministically.".to_string()))
    );

    state.apply_event(env(
        "s1",
        12,
        ServerEvent::SideChatPromoted { question_seq: 10 },
    ));
    assert!(state.right_pane.active_side().entries[0].promoted);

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

    // The history has arrived.
    state.replaying = false;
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
    // The transcript is loaded again, without the messages that the rewind removed.
    assert!(matches!(
        state.take_connection_commands().as_slice(),
        [.., ClientCommand::ResyncSession { session_id }] if session_id == "s1"
    ));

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
            model: None,
            acp_agent: None,
            worktree_id: None,
            branch: None,
            autonomy_mode: AutonomyMode::Supervised,
            status: zeal_protocol::SubagentStatus::Running,
            prompt: "Inspect files".to_string(),
            summary: None,
            error: None,
            diff_stat: None,
            plan: Vec::new(),
            recent_activity: Vec::new(),
            created_at: 1,
            finished_at: None,
        },
    }));
    assert_eq!(state.left_pane.subagents.len(), 1);

    state.apply_event(global_env(ServerEvent::ProviderHealthUpdated {
        providers: vec![ProviderHealthEntry {
            backend: BackendKind::Claude,
            acp_agent: None,
            llm_provider: None,
            detail: None,
            status: ProviderHealthStatus::Ready,
            sign_in: None,
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: Vec::new(),
            last_checked_at: 1_760_000_000,
        }],
    }));
    assert_eq!(state.left_pane.providers.len(), 1);

    let sessions = vec![
        SessionSummary {
            account: None,
            session_id: "s1".to_string(),
            title: "First".to_string(),
            workspace_root: "E:\\repo-a".to_string(),
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            autonomy_mode: AutonomyMode::Supervised,
            pinned: false,
            archived: false,
            last_message_at: 100,
            created_at: 100,
            activity: zeal_protocol::SessionActivity::default(),
        },
        SessionSummary {
            account: None,
            session_id: "s2".to_string(),
            title: "Second".to_string(),
            workspace_root: "E:\\repo-b".to_string(),
            active_backend: BackendKind::Codex,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            autonomy_mode: AutonomyMode::Plan,
            pinned: false,
            archived: false,
            last_message_at: 200,
            created_at: 200,
            activity: zeal_protocol::SessionActivity::default(),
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
    state.right_pane.open_terminal("s2", 10, 40);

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

    // The tab is named after the shell; the whole title stays available.
    state.right_pane.open_tab(RightPaneTab::Terminal);
    let entry = state.right_pane.tab_entries[0];
    let titles = |state: &GuiState| state.right_pane.tab_titles(Some("s1"), entry);
    assert_eq!(titles(&state).0, "Terminal");
    state
        .right_pane
        .terminal_for_session_mut("s1")
        .expect("terminal")
        .process_bytes(b"\x1b]0;C:\\Program Files\\PowerShell\\7\\pwsh.exe\x07");
    assert_eq!(
        titles(&state),
        (
            "pwsh".to_string(),
            "C:\\Program Files\\PowerShell\\7\\pwsh.exe".to_string()
        )
    );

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
fn a_terminal_that_ran_before_it_was_opened_is_started_with_its_history() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    let output = |output_seq, data: &str| {
        global_env(ServerEvent::TerminalOutput {
            session_id: "s1".to_string(),
            terminal_id: 5,
            output_seq,
            data: data.to_string(),
        })
    };
    state.apply_event(output(500, "late"));
    assert!(state.active_terminal().is_none());

    let commands = commands_for_right_tab(&mut state, RightPaneTab::Terminal, 10, 40);
    assert!(matches!(
        commands.as_slice(),
        [ClientCommand::StartTerminal { .. }]
    ));
    state.apply_event(global_env(ServerEvent::TerminalStarted {
        session_id: "s1".to_string(),
        terminal_id: 5,
        output_seq: 501,
        tail: "early late".to_string(),
    }));
    state.apply_event(output(502, "!"));
    let screen = state.active_terminal().expect("terminal");
    assert_eq!(screen.visible_lines()[0], "early late!");

    // The same goes for one that ended.
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state.apply_event(global_env(ServerEvent::TerminalExited {
        session_id: "s1".to_string(),
        terminal_id: 5,
        exit_code: Some(0),
    }));
    assert!(state.active_terminal().is_none());
}

#[test]
fn a_diff_is_requested_again_after_a_reconnect_and_keeps_the_selection() {
    let mut diffs = DiffPanelState::default();
    let files = sample_diff_files("h1", "h2");
    diffs.expect_worktree(Some("wt-1".to_string()));
    // The connection ends before the answer.
    diffs.mark_outdated();
    assert!(!diffs.awaits("wt-1"));

    diffs.expect_worktree(Some("wt-1".to_string()));
    assert!(diffs.awaits("wt-1"));
    diffs.apply_diff("wt-1".to_string(), files.clone());
    diffs.set_hunk_accepted("h2", false);
    diffs.mark_outdated();
    assert!(!diffs.awaits("wt-1"));

    diffs.expect_worktree(Some("wt-1".to_string()));
    diffs.apply_diff("wt-1".to_string(), files);
    assert!(diffs.awaits("wt-1"));
    assert!(diffs.is_hunk_accepted("h1"));
    assert!(!diffs.is_hunk_accepted("h2"));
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
            thread_id: None,
            quote: None,
            target: None,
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
        request_id: None,
    }));

    // Events for another session must not mutate active session's panes
    state.apply_event(env(
        "s2",
        1,
        ServerEvent::SideChatQuestion {
            content: "s2 question".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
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
        request_id: None,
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

    assert_eq!(state.right_pane.active_side().entries.len(), 1);
    assert_eq!(
        state.right_pane.active_side().entries[0].question,
        "s1 question"
    );
    assert_eq!(state.right_pane.active_files().entries.len(), 1);
    assert_eq!(state.right_pane.active_files().entries[0].path, "a.rs");
    assert!(state.right_pane.checkpoints.checkpoints.is_empty());

    // Switching sessions clears previous session's right-pane views
    state.select_session("s2".to_string());
    assert!(state.right_pane.active_side().entries.is_empty());
    assert!(state.right_pane.active_files().entries.is_empty());
    assert!(state.right_pane.active_diffs().files.is_empty());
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
        [ClientCommand::RestoreCheckpoint {
            session_id: "s1".to_string(),
            checkpoint_id: "cp-1".to_string(),
        }]
    );
    assert!(state.action_in_flight());

    // Second confirm or new request while in-flight is blocked
    assert_eq!(state.confirm_pending_action(), []);
    state.request_confirmation(PendingConfirmation::DiscardWorktree {
        worktree_id: "wt-1".to_string(),
    });
    assert!(state.pending_confirmation.is_none());

    // Rejection clears in-flight lock and exposes reason
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "pre_merge hook failed".to_string(),
    }));
    assert!(!state.action_in_flight());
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

fn worktree(id: &str, session_id: &str, status: WorktreeStatus) -> WorktreeSummary {
    WorktreeSummary {
        id: id.to_string(),
        session_id: session_id.to_string(),
        path: format!("E:\\repo\\.zeal\\worktrees\\{id}"),
        branch: format!("zeal/{id}"),
        base_oid: "abc".to_string(),
        changed_files: 1,
        status,
        created_at: 1,
    }
}

fn session_state() -> GuiState {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state
}

#[test]
fn keys_go_to_the_visible_input_and_to_open_modals_first() {
    let mut state = session_state();
    state.right_pane_open = true;
    state.left_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Terminal);
    state.input_focus = InputFocus::Terminal;
    assert_eq!(state.key_target(), KeyTarget::Terminal);

    state.palette.open(Vec::new());
    assert_eq!(state.key_target(), KeyTarget::Palette);
    state.request_confirmation(PendingConfirmation::CloseTerminal {
        session_id: "s1".to_string(),
    });
    assert_eq!(state.key_target(), KeyTarget::Confirmation);
    state.cancel_confirmation();
    state.palette.close();

    // A focused input that is hidden gets no keys.
    state.right_pane.open_tab(RightPaneTab::Diffs);
    assert_eq!(state.key_target(), KeyTarget::Composer);
    state.right_pane.open_tab(RightPaneTab::SideChat);
    state.input_focus = InputFocus::SideChatInput;
    assert_eq!(state.key_target(), KeyTarget::SideChat);
    state.input_focus = InputFocus::ThreadFilter;
    assert_eq!(state.key_target(), KeyTarget::ThreadFilter);
    state.left_pane_open = false;
    assert_eq!(state.key_target(), KeyTarget::Composer);

    state.toggle_search();
    assert_eq!(state.key_target(), KeyTarget::Search);
    state.toggle_search();
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // What is typed next must not run in the shell of another session.
    for session in ["s2", "s2"] {
        state.right_pane.open_tab(RightPaneTab::Terminal);
        state.input_focus = InputFocus::Terminal;
        state.select_session(session.to_string());
        assert_eq!(state.key_target(), KeyTarget::Composer);
    }
    state.input_focus = InputFocus::Terminal;
    state.begin_new_session();
    assert_eq!(state.key_target(), KeyTarget::Composer);
}

#[test]
fn an_action_is_done_only_when_its_own_result_arrives() {
    let mut state = session_state();
    let merge = PendingConfirmation::MergeWorktreeHunks {
        worktree_id: "wt-1".to_string(),
        hunk_ids: vec!["h1".to_string()],
        file_count: 1,
    };
    state.request_confirmation(merge.clone());
    assert_eq!(state.confirm_pending_action().len(), 1);

    // Results of other worktrees and actions.
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::WorktreeMerged {
            worktree_id: "wt-2".to_string(),
            applied_files: Vec::new(),
            applied_hunks: 0,
            applied_hunk_ids: Vec::new(),
        },
    ));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::WorktreeStatusChanged {
            worktree: worktree("wt-1", "s1", WorktreeStatus::Active),
        },
    ));
    assert_eq!(state.in_flight, Some(merge.clone()));

    state.apply_event(env(
        "s1",
        3,
        ServerEvent::WorktreeMerged {
            worktree_id: "wt-1".to_string(),
            applied_files: vec!["src/lib.rs".to_string()],
            applied_hunks: 1,
            applied_hunk_ids: vec!["h1".to_string()],
        },
    ));
    assert!(!state.action_in_flight());

    // No result can arrive any more.
    state.request_confirmation(merge.clone());
    let _ = state.confirm_pending_action();
    state.worktree_pending = true;
    state.disconnect("daemon ended".to_string());
    assert!(!state.action_in_flight());
    assert!(!state.worktree_pending);

    state.request_confirmation(merge);
    let _ = state.confirm_pending_action();
    state.select_session("s2".to_string());
    assert!(!state.action_in_flight());
}

#[test]
fn merged_hunks_cannot_be_selected_again() {
    let mut state = session_state();
    let files = sample_diff_files("h1", "h2");
    let show = |state: &mut GuiState| {
        state
            .right_pane
            .active_diffs_mut()
            .expect_worktree(Some("wt-1".to_string()));
        state.apply_event(global_env(ServerEvent::DiffUpdated {
            worktree_id: "wt-1".to_string(),
            files: files.clone(),
        }));
    };
    show(&mut state);
    state
        .right_pane
        .active_diffs_mut()
        .set_hunk_accepted("h2", false);
    state.request_confirmation(PendingConfirmation::MergeWorktreeHunks {
        worktree_id: "wt-1".to_string(),
        hunk_ids: vec!["h1".to_string()],
        file_count: 1,
    });
    let _ = state.confirm_pending_action();
    // The rejection of an unrelated command.
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "no terminal is running".to_string(),
    }));
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::WorktreeMerged {
            worktree_id: "wt-1".to_string(),
            applied_files: vec!["src/lib.rs".to_string()],
            applied_hunks: 1,
            applied_hunk_ids: vec!["h1".to_string()],
        },
    ));

    // The diff still contains the hunk, also after a visit to another session.
    state.select_session("s2".to_string());
    state.select_session("s1".to_string());
    show(&mut state);
    let diffs = state.right_pane.active_diffs_mut();
    assert!(diffs.is_hunk_merged("h1"));
    assert!(!diffs.is_hunk_accepted("h1"));
    diffs.toggle_hunk("h1");
    diffs.set_hunk_accepted("h1", true);
    assert!(!diffs.is_hunk_accepted("h1"));
    assert!(diffs.is_hunk_accepted("h2"));
    assert_eq!(
        diffs.build_apply_command(),
        Some(ClientCommand::ApplyWorktreeHunks {
            worktree_id: "wt-1".to_string(),
            selected_hunk_ids: vec!["h2".to_string()],
        })
    );
}

#[test]
fn worktrees_of_other_sessions_are_not_shown() {
    let mut state = session_state();
    let list = |worktrees| global_env(ServerEvent::WorktreeList { worktrees });
    state.apply_event(list(vec![worktree("wt-1", "s1", WorktreeStatus::Active)]));
    assert_eq!(state.active_worktree_id.as_deref(), Some("wt-1"));
    state
        .right_pane
        .active_diffs_mut()
        .expect_worktree(Some("wt-1".to_string()));
    state.apply_event(global_env(ServerEvent::DiffUpdated {
        worktree_id: "wt-1".to_string(),
        files: sample_diff_files("h1", "h2"),
    }));

    state.apply_event(list(vec![worktree("wt-9", "s9", WorktreeStatus::Active)]));
    state.apply_event(global_env(ServerEvent::WorktreeStatusChanged {
        worktree: worktree("wt-9", "s9", WorktreeStatus::Active),
    }));
    assert_eq!(state.active_worktree_id.as_deref(), Some("wt-1"));
    assert_eq!(state.right_pane.active_diffs().files.len(), 1);

    state.apply_event(list(vec![worktree("wt-1", "s1", WorktreeStatus::Merged)]));
    assert_eq!(state.active_worktree_id, None);
    assert!(state.right_pane.active_diffs().files.is_empty());
}

#[test]
fn worktree_prompt_gating_failure_restore_and_reopen_display() {
    let mut state = session_state();
    state.set_checkout_mode(CheckoutMode::Worktree);
    let attachment = AttachedFile::from_path(std::path::PathBuf::from("E:\\repo\\note.txt"));
    state.queue_worktree_prompt(PendingWorktreePrompt {
        session_id: "s1".to_string(),
        content: "fix bug\n\nattached".to_string(),
        raw_input: "fix bug".to_string(),
        attached_files: vec![attachment.clone()],
    });
    assert!(state.worktree_pending);
    assert!(state.is_worktree_locked());
    assert_eq!(state.checkout_label(), "Creating worktree…");
    // Cannot unlock back to Local while creation is pending.
    state.set_checkout_mode(CheckoutMode::Local);
    assert_eq!(state.checkout_mode, CheckoutMode::Worktree);

    // Creation failure restores composer text & attachments and records a clear notice.
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "git worktree add failed".to_string(),
    }));
    assert!(!state.worktree_pending);
    assert!(state.pending_worktree_prompt.is_none());
    assert_eq!(state.composer_text, "fix bug");
    assert_eq!(state.attached_files, vec![attachment]);
    assert!(state.blocks.iter().any(|b| matches!(
        b,
        ChatBlock::SystemNotice(msg)
            if msg.contains("Worktree creation failed") && msg.contains("local checkout")
    )));

    // Activating a worktree binds path, branch, and locks the toggle.
    let wt = worktree("wt-1", "s1", WorktreeStatus::Active);
    state.apply_event(global_env(ServerEvent::WorktreeStatusChanged {
        worktree: wt.clone(),
    }));
    assert_eq!(state.active_worktree_id.as_deref(), Some("wt-1"));
    assert_eq!(
        state.active_worktree_path.as_deref(),
        Some(wt.path.as_str())
    );
    assert_eq!(
        state.active_worktree_branch.as_deref(),
        Some(wt.branch.as_str())
    );
    assert_eq!(state.checkout_mode, CheckoutMode::Worktree);
    assert!(state.is_worktree_locked());
    assert_eq!(state.displayed_branch_label(), wt.branch);
    assert_eq!(state.execution_directory(), wt.path);
    state.set_checkout_mode(CheckoutMode::Local);
    assert_eq!(state.checkout_mode, CheckoutMode::Worktree);

    // Switching sessions clears active worktree metadata and mode.
    state.select_session("s2".to_string());
    assert_eq!(state.active_worktree_id, None);
    assert_eq!(state.active_worktree_path, None);
    assert_eq!(state.active_worktree_branch, None);
    assert_eq!(state.checkout_mode, CheckoutMode::Local);

    // Reopening s1 + WorktreeList restores Worktree mode, branch, and execution directory.
    state.select_session("s1".to_string());
    state.apply_event(global_env(ServerEvent::WorktreeList {
        worktrees: vec![wt.clone()],
    }));
    assert_eq!(state.checkout_mode, CheckoutMode::Worktree);
    assert_eq!(state.active_worktree_id.as_deref(), Some("wt-1"));
    assert_eq!(state.displayed_branch_label(), wt.branch);
    assert_eq!(state.execution_directory(), wt.path);
}

#[test]
fn a_diff_shows_hidden_characters_and_whole_lines() {
    let long = format!("    let path = \"{}\"; // \u{202E}end\n", "x".repeat(600));
    let whole = whole_diff_text(&long, 4);
    assert_eq!(whole, long.trim_end().replace('\u{202E}', "<U+202E>"));
    assert_eq!(whole_diff_text("x\r", 4), "x<U+000D>");
}

#[test]
fn opening_a_session_loads_what_the_panes_show() {
    let mut state = session_state();
    state.right_pane_open = false;
    let base = commands_for_session(&mut state, "s1", 24, 80);
    assert!(matches!(base[0], ClientCommand::ResyncSession { .. }));
    assert!(
        base.iter()
            .any(|c| matches!(c, ClientCommand::GetWorkspaceTrust { .. }))
    );
    assert!(
        base.iter()
            .any(|c| matches!(c, ClientCommand::ListWorktrees { .. }))
    );

    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Terminal);
    let start = ClientCommand::StartTerminal {
        session_id: "s1".to_string(),
        cols: 80,
        rows: 24,
    };
    assert_eq!(
        commands_for_session(&mut state, "s1", 24, 80).last(),
        Some(&start)
    );
    // Attached already, until the connection is lost.
    assert_ne!(
        commands_for_session(&mut state, "s1", 24, 80).last(),
        Some(&start)
    );
    state.right_pane.forget_terminals();
    assert_eq!(
        commands_for_session(&mut state, "s1", 24, 80).last(),
        Some(&start)
    );

    // The replay of the session must not drop what was requested with it.
    state.right_pane.open_tab(RightPaneTab::Files);
    let _ = commands_for_session(&mut state, "s1", 24, 80);
    state.right_pane.active_files_mut().entries = vec![WorkspaceFileEntry {
        path: "a.rs".to_string(),
        is_dir: false,
        size_bytes: None,
    }];
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "First".to_string(),
        },
    ));
    assert_eq!(state.right_pane.active_files().entries.len(), 1);
}

#[test]
fn ending_a_running_shell_needs_a_confirmation() {
    let mut state = session_state();
    state.right_pane.open_terminal("s1", 24, 80);
    state.request_confirmation(PendingConfirmation::RestartTerminal {
        session_id: "s1".to_string(),
        rows: 30,
        cols: 90,
    });
    assert_eq!(
        state.confirm_pending_action(),
        [
            ClientCommand::CloseTerminal {
                session_id: "s1".to_string(),
            },
            ClientCommand::StartTerminal {
                session_id: "s1".to_string(),
                cols: 90,
                rows: 30,
            },
        ]
    );
    assert!(!state.action_in_flight());

    state.request_confirmation(PendingConfirmation::CloseTerminal {
        session_id: "s1".to_string(),
    });
    assert_eq!(state.confirm_pending_action().len(), 1);
    assert!(state.active_terminal().is_some_and(|s| s.is_exited()));
}

#[test]
fn palette_shows_the_files_found_for_its_query() {
    let mut state = session_state();
    state.palette.open(Vec::new());
    state.palette.set_query("widget".to_string());
    let found = |query: &str, label: &str| {
        global_env(ServerEvent::MentionSuggestions {
            query: query.to_string(),
            items: vec![MentionSuggestion {
                kind: MentionSuggestionKind::File,
                label: label.to_string(),
                detail: String::new(),
                insert_text: format!("@{label}"),
            }],
        })
    };
    state.apply_event(found("widg", "src/widget_old.rs"));
    assert!(state.palette.filtered_items().is_empty());
    state.apply_event(found("widget", "src/widget.rs"));
    assert_eq!(
        state.palette.confirm(),
        Some(PaletteAction::OpenFile("src/widget.rs".to_string()))
    );
}

#[test]
fn file_viewer_pages_through_long_files() {
    let mut state = session_state();
    let files = state.right_pane.active_files_mut();
    let total = 2 * FILE_PAGE_LINES + 5;
    let mut show = |start: usize| {
        let command = files.read_page("s1", "a.rs".to_string(), start);
        let ClientCommand::ReadWorkspaceFile {
            start_line: Some(first),
            end_line: Some(last),
            ..
        } = command
        else {
            panic!("expected a page, got {command:?}");
        };
        let last = last.min(total);
        let content = "x\n".repeat(last + 1 - first);
        files.apply_file_content("a.rs".to_string(), first, total, false, content);
        (
            files.shown_lines(),
            files.previous_page(),
            files.next_page(),
        )
    };
    let page = FILE_PAGE_LINES;
    assert_eq!(show(1), (Some((1, page)), None, Some(page + 1)));
    assert_eq!(
        show(page + 1),
        (Some((page + 1, 2 * page)), Some(1), Some(2 * page + 1))
    );
    assert_eq!(
        show(2 * page + 1),
        (Some((2 * page + 1, total)), Some(page + 1), None)
    );
    assert_eq!(files.rows(40, 4).last().map(|row| row.line), Some(total));
}

#[test]
fn left_pane_puts_running_work_first_and_filters_threads() {
    let mut state = session_state();
    let task = |id: &str, status, created_at| TaskSummary {
        id: id.to_string(),
        workspace_root: "E:\\repo".to_string(),
        prompt: id.to_string(),
        backend: None,
        acp_agent: None,
        isolation: TaskIsolation::Worktree,
        autonomy_mode: AutonomyMode::Supervised,
        status,
        session_id: None,
        worktree_id: None,
        error: None,
        created_at,
        finished_at: None,
    };
    state.left_pane.set_tasks(vec![
        task("done-old", TaskStatus::Done, 1),
        task("queued", TaskStatus::Queued, 2),
        task("done-new", TaskStatus::Failed, 9),
        task("running", TaskStatus::Running, 3),
    ]);
    let order: Vec<&str> = state
        .left_pane
        .ordered_tasks()
        .iter()
        .map(|t| t.id.as_str())
        .collect();
    // Failed tasks sort ahead of queued work so failures needing attention stay visible.
    assert_eq!(order, ["running", "done-new", "queued", "done-old"]);

    for (id, status) in [
        ("a", zeal_protocol::SubagentStatus::Completed),
        ("b", zeal_protocol::SubagentStatus::Running),
        ("c", zeal_protocol::SubagentStatus::Completed),
    ] {
        state.left_pane.upsert_subagent(SubagentSummary {
            agent_id: id.to_string(),
            parent_agent_id: None,
            session_id: id.to_string(),
            backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            worktree_id: None,
            branch: None,
            autonomy_mode: AutonomyMode::Supervised,
            status,
            prompt: format!("task {id}"),
            summary: None,
            error: None,
            diff_stat: None,
            plan: Vec::new(),
            recent_activity: Vec::new(),
            created_at: 1,
            finished_at: None,
        });
    }
    let order: Vec<&str> = state
        .left_pane
        .ordered_subagents()
        .iter()
        .map(|a| a.agent_id.as_str())
        .collect();
    assert_eq!(order, ["b", "c", "a"]);

    let session = |id: &str, title: &str, root: &str| SessionSummary {
        account: None,
        session_id: id.to_string(),
        title: title.to_string(),
        workspace_root: root.to_string(),
        active_backend: BackendKind::Claude,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        autonomy_mode: AutonomyMode::Supervised,
        pinned: false,
        archived: false,
        last_message_at: 1,
        created_at: 1,
        activity: zeal_protocol::SessionActivity::default(),
    };
    let sessions = [
        session("s1", "Fix the Parser", "E:\\one"),
        session("s2", "Docs", "E:\\parser-tools"),
        session("s3", "Other", "E:\\two"),
    ];
    state.left_pane.thread_filter = " PARSER ".to_string();
    let found: usize = state
        .left_pane
        .sessions_by_workspace(&sessions)
        .iter()
        .map(|(_, sessions)| sessions.len())
        .sum();
    assert_eq!(found, 2);
}

#[test]
fn left_pane_sidebar_work_priority_counts_and_pagination() {
    use zeal_gui::right_pane::{DEFAULT_SIDEBAR_TASK_ROWS, SidebarWorkCounts};
    use zeal_protocol::SubagentStatus;

    let task = |id: &str, status, created_at| TaskSummary {
        id: id.to_string(),
        workspace_root: "E:\\repo".to_string(),
        prompt: id.to_string(),
        backend: None,
        acp_agent: None,
        isolation: TaskIsolation::Worktree,
        autonomy_mode: AutonomyMode::Supervised,
        status,
        session_id: None,
        worktree_id: None,
        error: None,
        created_at,
        finished_at: None,
    };
    let subagent = |id: &str, status| SubagentSummary {
        agent_id: id.to_string(),
        parent_agent_id: None,
        session_id: id.to_string(),
        backend: BackendKind::Claude,
        model: None,
        acp_agent: None,
        worktree_id: None,
        branch: None,
        autonomy_mode: AutonomyMode::Supervised,
        status,
        prompt: format!("agent {id}"),
        summary: None,
        error: None,
        diff_stat: None,
        plan: Vec::new(),
        recent_activity: Vec::new(),
        created_at: 1,
        finished_at: None,
    };

    // Empty state: hidden section and zeroed counts.
    let mut state = session_state();
    assert!(!state.left_pane.has_tasks_or_subagents());
    assert_eq!(
        state.left_pane.task_status_counts(),
        SidebarWorkCounts::default()
    );
    assert_eq!(
        state.left_pane.visible_task_limit(),
        DEFAULT_SIDEBAR_TASK_ROWS
    );
    assert_eq!(
        state.left_pane.visible_subagent_limit(),
        DEFAULT_SIDEBAR_TASK_ROWS
    );

    // Single running task.
    state
        .left_pane
        .set_tasks(vec![task("solo", TaskStatus::Running, 1)]);
    assert!(state.left_pane.has_tasks_or_subagents());
    assert_eq!(
        state.left_pane.task_status_counts(),
        SidebarWorkCounts {
            attention: 0,
            running: 1,
            tasks: 1,
            subagents: 0,
        }
    );

    // Mixed task states: Parked > Running > Failed > Queued > Done/Cancelled, newest first per tier.
    state.left_pane.set_tasks(vec![
        task("cancelled-new", TaskStatus::Cancelled, 99),
        task("done-old", TaskStatus::Done, 1),
        task("done-new", TaskStatus::Done, 50),
        task("queued-old", TaskStatus::Queued, 2),
        task("queued-new", TaskStatus::Queued, 20),
        task("failed-old", TaskStatus::Failed, 3),
        task("failed-new", TaskStatus::Failed, 30),
        task("running-old", TaskStatus::Running, 4),
        task("running-new", TaskStatus::Running, 40),
        task("parked-old", TaskStatus::Parked, 5),
        task("parked-new", TaskStatus::Parked, 15),
    ]);
    let task_order: Vec<&str> = state
        .left_pane
        .ordered_tasks()
        .iter()
        .map(|t| t.id.as_str())
        .collect();
    assert_eq!(
        task_order,
        [
            "parked-new",
            "parked-old",
            "running-new",
            "running-old",
            "failed-new",
            "failed-old",
            "queued-new",
            "queued-old",
            "cancelled-new",
            "done-new",
            "done-old",
        ]
    );

    // Mixed subagents: Running > Failed > Completed/Cancelled, reverse-insertion order per tier.
    for (id, status) in [
        ("done-1", SubagentStatus::Completed),
        ("fail-1", SubagentStatus::Failed),
        ("run-1", SubagentStatus::Running),
        ("cancel-1", SubagentStatus::Cancelled),
        ("fail-2", SubagentStatus::Failed),
        ("run-2", SubagentStatus::Running),
    ] {
        state.left_pane.upsert_subagent(subagent(id, status));
    }
    let agent_order: Vec<&str> = state
        .left_pane
        .ordered_subagents()
        .iter()
        .map(|a| a.agent_id.as_str())
        .collect();
    assert_eq!(
        agent_order,
        ["run-2", "run-1", "fail-2", "fail-1", "cancel-1", "done-1"]
    );
    assert_eq!(
        state.left_pane.task_status_counts(),
        SidebarWorkCounts {
            attention: 6, // 2 parked + 2 failed tasks + 2 failed subagents
            running: 4,   // 2 running tasks + 2 running subagents
            tasks: 11,
            subagents: 6,
        }
    );

    // 51 tasks: reveal_more exposes the 51st entry without dropping data; reset returns to 50.
    state.left_pane.subagents.clear();
    let mut many_tasks: Vec<TaskSummary> = (0..51)
        .map(|i| task(&format!("task-{i:02}"), TaskStatus::Done, i as i64))
        .collect();
    state.left_pane.set_tasks(many_tasks.clone());
    assert_eq!(state.left_pane.tasks.len(), 51);
    let initial_limit = state.left_pane.visible_task_limit();
    assert_eq!(initial_limit, DEFAULT_SIDEBAR_TASK_ROWS);
    let ordered = state.left_pane.ordered_tasks();
    assert_eq!(ordered.len() - initial_limit, 1);
    assert_eq!(ordered[50].id, "task-00");
    state.left_pane.reveal_more_tasks();
    assert!(state.left_pane.visible_task_limit() >= 51);
    let revealed_ids: Vec<&str> = state
        .left_pane
        .ordered_tasks()
        .into_iter()
        .take(state.left_pane.visible_task_limit())
        .map(|t| t.id.as_str())
        .collect();
    assert_eq!(revealed_ids.len(), 51);
    assert!(revealed_ids.contains(&"task-00"));

    // Live status change from Queued -> Parked increments attention, promotes task, and keeps limit.
    let saved_limit = state.left_pane.tasks_display_limit;
    many_tasks[0].status = TaskStatus::Queued;
    state.left_pane.set_tasks(many_tasks.clone());
    assert_eq!(state.left_pane.task_status_counts().attention, 0);
    many_tasks[0].status = TaskStatus::Parked;
    state.left_pane.set_tasks(many_tasks);
    assert_eq!(state.left_pane.task_status_counts().attention, 1);
    assert_eq!(state.left_pane.ordered_tasks()[0].id, "task-00");
    assert_eq!(state.left_pane.tasks_display_limit, saved_limit);
    assert_eq!(state.left_pane.tasks.len(), 51);

    state.left_pane.reset_task_limit();
    assert_eq!(
        state.left_pane.visible_task_limit(),
        DEFAULT_SIDEBAR_TASK_ROWS
    );

    // 51 subagents: reveal_more exposes the 51st entry without dropping data; reset returns to 50.
    state.left_pane.subagents.clear();
    for i in 0..51 {
        state.left_pane.upsert_subagent(subagent(
            &format!("agent-{i:02}"),
            SubagentStatus::Completed,
        ));
    }
    assert_eq!(state.left_pane.subagents.len(), 51);
    let initial_agent_limit = state.left_pane.visible_subagent_limit();
    assert_eq!(initial_agent_limit, DEFAULT_SIDEBAR_TASK_ROWS);
    let ordered_agents = state.left_pane.ordered_subagents();
    assert_eq!(ordered_agents.len() - initial_agent_limit, 1);
    assert_eq!(ordered_agents[50].agent_id, "agent-00");
    state.left_pane.reveal_more_subagents();
    assert!(state.left_pane.visible_subagent_limit() >= 51);
    let revealed_agents: Vec<&str> = state
        .left_pane
        .ordered_subagents()
        .into_iter()
        .take(state.left_pane.visible_subagent_limit())
        .map(|a| a.agent_id.as_str())
        .collect();
    assert_eq!(revealed_agents.len(), 51);
    assert!(revealed_agents.contains(&"agent-00"));
    assert_eq!(state.left_pane.subagents.len(), 51);

    state.left_pane.reset_subagent_limit();
    assert_eq!(
        state.left_pane.visible_subagent_limit(),
        DEFAULT_SIDEBAR_TASK_ROWS
    );
}

#[test]
fn settings_snapshot_hydrates_available_backends_and_model_groups() {
    use zeal_gui::models::ProviderBrand;
    use zeal_protocol::{
        ApiKeySource, BackendAvailability, LlmProviderKind, ProviderKeyStatus, SecretText,
    };

    let mut state = session_state();
    state.apply_event(global_env(ServerEvent::SettingsSnapshot {
        raw_toml: SecretText::from(""),
        sha256: "abc".to_string(),
        provider_keys: vec![
            ProviderKeyStatus {
                provider: LlmProviderKind::Anthropic,
                source: ApiKeySource::Keychain,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::OpenAi,
                source: ApiKeySource::None,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::Gemini,
                source: ApiKeySource::None,
            },
        ],
        available_backends: vec![
            BackendAvailability {
                backend: BackendKind::Claude,
                acp_agent: None,
                available: false,
            },
            BackendAvailability {
                backend: BackendKind::Codex,
                acp_agent: None,
                available: true,
            },
        ],
        restart_required: Vec::new(),
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));

    let groups = state.visible_model_groups();
    assert!(groups.iter().any(|g| g.brand == ProviderBrand::Anthropic));
    assert!(!groups.iter().any(|g| g.brand == ProviderBrand::Codex));
}

#[test]
fn session_updated_syncs_reasoning_effort_and_context_window() {
    use zeal_gui::models::ReasoningLevel;

    let mut state = session_state();
    state.apply_event(global_env(ServerEvent::SessionUpdated {
        account: None,
        session_id: "s1".to_string(),
        autonomy_mode: AutonomyMode::Supervised,
        active_backend: BackendKind::Native,
        model: Some("gemini/gemini-2.5-pro".to_string()),
        acp_agent: None,
        reasoning_effort: Some("high".to_string()),
    }));
    assert_eq!(state.active_reasoning_level(), Some(ReasoningLevel::High));
    assert_eq!(state.context_gauge.window_tokens, 1_000_000);

    state.apply_event(global_env(ServerEvent::SessionUpdated {
        account: None,
        session_id: "s1".to_string(),
        autonomy_mode: AutonomyMode::Supervised,
        active_backend: BackendKind::Native,
        model: Some("openai/gpt-4o".to_string()),
        acp_agent: None,
        reasoning_effort: None,
    }));
    assert_eq!(state.active_reasoning_level(), None);
    assert_eq!(state.context_gauge.window_tokens, 128_000);
}

#[test]
fn model_menu_closes_on_overlay_transitions() {
    let mut state = session_state();
    state.model_menu_open = true;
    state.toggle_search();
    assert!(!state.model_menu_open);

    state.model_menu_open = true;
    let _ = state.open_settings(zeal_gui::settings_model::SettingsSection::Models);
    assert!(!state.model_menu_open);

    state.model_menu_open = true;
    state.select_session("s2".to_string());
    assert!(!state.model_menu_open);
}

#[test]
fn select_session_and_new_session_sync_reasoning_effort_and_context_window() {
    use zeal_gui::models::ReasoningLevel;

    let mut state = session_state();
    state.workspace_root = "old".to_string();
    state.apply_event(global_env(ServerEvent::SessionList {
        sessions: vec![
            SessionSummary {
                account: None,
                session_id: "s1".to_string(),
                title: "Gemini".to_string(),
                workspace_root: "E:\\repo".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Native,
                model: Some("gemini/gemini-2.5-pro".to_string()),
                acp_agent: None,
                reasoning_effort: Some("high".to_string()),
                pinned: false,
                archived: false,
                last_message_at: 2,
                created_at: 2,
                activity: zeal_protocol::SessionActivity::default(),
            },
            SessionSummary {
                account: None,
                session_id: "s2".to_string(),
                title: "GPT-4o".to_string(),
                workspace_root: "E:\\repo".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Native,
                model: Some("openai/gpt-4o".to_string()),
                acp_agent: None,
                reasoning_effort: None,
                pinned: false,
                archived: false,
                last_message_at: 1,
                created_at: 1,
                activity: zeal_protocol::SessionActivity::default(),
            },
        ],
    }));
    assert_eq!(state.workspace_root, "E:\\repo");
    assert_eq!(state.active_reasoning_level(), Some(ReasoningLevel::High));
    assert_eq!(state.context_gauge.window_tokens, 1_000_000);

    state.select_session("s2".to_string());
    assert_eq!(state.reasoning_effort, None);
    assert_eq!(state.active_reasoning_level(), None);
    assert_eq!(state.context_gauge.window_tokens, 128_000);

    state.select_session("s1".to_string());
    assert_eq!(state.active_reasoning_level(), Some(ReasoningLevel::High));
    assert_eq!(state.context_gauge.window_tokens, 1_000_000);

    state.begin_new_session();
    assert_eq!(state.context_gauge.window_tokens, 1_000_000);
}

#[test]
fn one_card_per_pull() {
    use zeal_protocol::{
        PullChecksState, PullKey, PullLink, PullLookupOutcome, PullMetadata, PullRecord,
        PullSource, PullState, PullSuggestion,
    };

    let mut state = session_state();
    // Request pulls on session attach.
    let attach_cmds = commands_for_session(&mut state, "s1", 24, 80);
    assert!(attach_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::GetSessionPulls {
            session_id,
            refresh: false,
            ..
        } if session_id == "s1"
    )));

    let ClientCommand::GetSessionPulls {
        generation: gen_a1, ..
    } = state.request_pulls(false)
    else {
        panic!("expected GetSessionPulls");
    };

    let key_upper = PullKey {
        owner: "Acme".to_string(),
        repo: "Zeal".to_string(),
        number: 42,
    };
    let key_lower = PullKey {
        owner: "acme".to_string(),
        repo: "zeal".to_string(),
        number: 42,
    };
    let link_first = PullLink {
        key: key_upper.clone(),
        first_seq: 3,
        source: PullSource::Manual,
    };
    let link_dup = PullLink {
        key: key_lower,
        first_seq: 99,
        source: PullSource::BranchConfirmed,
    };

    // Apply broadcast replay twice with different casing.
    state.apply_event(global_env(ServerEvent::SessionPullsUpdated {
        session_id: "s1".to_string(),
        links: vec![link_first.clone(), link_dup],
        discovery_enabled: false,
    }));
    assert_eq!(state.pulls.len(), 1);
    assert_eq!(state.pulls[0].link.first_seq, 3);
    assert_eq!(state.pulls[0].link.key.owner, "Acme");

    // Apply metadata refresh matching gen_a1.
    state.apply_event(global_env(ServerEvent::SessionPulls {
        session_id: "s1".to_string(),
        generation: gen_a1,
        discovery_enabled: true,
        origin: Some(("Acme".to_string(), "Zeal".to_string())),
        branch: Some("feat/prs".to_string()),
        pulls: vec![PullRecord {
            link: PullLink {
                key: key_upper.clone(),
                first_seq: 3,
                source: PullSource::Manual,
            },
            metadata: Some(PullMetadata {
                title: "Add PR cards".to_string(),
                head_branch: "feat/prs".to_string(),
                base_branch: "main".to_string(),
                state: PullState::Open,
                checks: PullChecksState::Passed,
                checked_at_unix: 1_700_000_100,
                stale: false,
            }),
            outcome: Some(PullLookupOutcome::Ok),
            url: key_upper.canonical_url(),
        }],
        suggestions: vec![PullSuggestion {
            key: PullKey {
                owner: "Acme".to_string(),
                repo: "Zeal".to_string(),
                number: 43,
            },
            title: "Suggested PR".to_string(),
            head_branch: "feat/prs".to_string(),
            base_branch: "main".to_string(),
            state: PullState::Draft,
        }],
        discovery_outcome: Some(PullLookupOutcome::Ok),
    }));
    assert_eq!(state.pulls.len(), 1);
    assert_eq!(state.pulls[0].link.first_seq, 3);
    assert_eq!(
        state.pulls[0].metadata.as_ref().map(|m| m.title.as_str()),
        Some("Add PR cards")
    );
    assert_eq!(state.pull_suggestions.len(), 1);
    let badge = state.review_pull_badge(Some("feat/prs")).expect("badge");
    assert_eq!(badge.key.number, 42);
    assert_eq!(badge.label, "#42 · CI passed");

    // Assistant markdown blocks are untouched by PR card state.
    assert!(state.blocks.is_empty());

    // Offline refresh keeps stale metadata usable.
    let ClientCommand::GetSessionPulls {
        generation: gen_a2, ..
    } = state.request_pulls(true)
    else {
        panic!("expected GetSessionPulls");
    };
    state.apply_event(global_env(ServerEvent::SessionPulls {
        session_id: "s1".to_string(),
        generation: gen_a2,
        discovery_enabled: true,
        origin: Some(("Acme".to_string(), "Zeal".to_string())),
        branch: Some("feat/prs".to_string()),
        pulls: vec![PullRecord {
            link: link_first.clone(),
            metadata: Some(PullMetadata {
                title: "Add PR cards".to_string(),
                head_branch: "feat/prs".to_string(),
                base_branch: "main".to_string(),
                state: PullState::Open,
                checks: PullChecksState::Unavailable,
                checked_at_unix: 1_700_000_100,
                stale: true,
            }),
            outcome: Some(PullLookupOutcome::Offline),
            url: key_upper.canonical_url(),
        }],
        suggestions: Vec::new(),
        discovery_outcome: Some(PullLookupOutcome::Offline),
    }));
    assert_eq!(state.pulls.len(), 1);
    assert_eq!(state.pulls[0].outcome, Some(PullLookupOutcome::Offline));
    assert!(state.pulls[0].metadata.as_ref().is_some_and(|m| m.stale));
    let badge = state.review_pull_badge(None).expect("badge");
    assert_eq!(badge.label, "#42 · Stale");

    // Switch chats (s1 -> s2 -> s1) and inject stale gen_a1 reply: must be dropped!
    state.select_session("s2".to_string());
    assert!(state.pulls.is_empty());
    state.select_session("s1".to_string());
    state.apply_event(global_env(ServerEvent::SessionPulls {
        session_id: "s1".to_string(),
        generation: gen_a1,
        discovery_enabled: false,
        origin: None,
        branch: None,
        pulls: vec![PullRecord {
            link: PullLink {
                key: PullKey {
                    owner: "Stale".to_string(),
                    repo: "Repo".to_string(),
                    number: 999,
                },
                first_seq: 1,
                source: PullSource::Manual,
            },
            metadata: None,
            outcome: None,
            url: "https://github.com/Stale/Repo/pull/999".to_string(),
        }],
        suggestions: Vec::new(),
        discovery_outcome: None,
    }));
    assert!(state.pulls.is_empty());

    // Link PR preview & confirm UX.
    state.open_link_pr();
    state.set_link_pr_input("https://evil.example/a/b/pull/1".to_string());
    assert!(state.link_pr_preview.is_none());
    assert!(state.link_pr_error.is_some());
    assert!(state.confirm_link_pr().is_none());

    state.set_link_pr_input("https://github.com/Acme/Zeal/pull/55".to_string());
    assert_eq!(
        state.link_pr_preview,
        Some(PullKey {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            number: 55,
        })
    );
    assert!(state.link_pr_error.is_none());
    assert_eq!(
        state.confirm_link_pr(),
        Some(ClientCommand::SetSessionPull {
            session_id: "s1".to_string(),
            key: PullKey {
                owner: "Acme".to_string(),
                repo: "Zeal".to_string(),
                number: 55,
            },
            linked: true,
            source: Some(PullSource::Manual),
        })
    );
    assert!(!state.link_pr_open);
}

#[test]
fn activity_yields_to_decisions() {
    let mut state = session_state();
    // Open a Terminal tab in the right pane and enter a composer draft.
    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Terminal);
    let previous_tab = state.right_pane.active_tab;
    assert_eq!(previous_tab, RightPaneTab::Terminal);
    let original_draft = "keep this draft untouched".to_string();
    state.composer_text = original_draft.clone();

    // Pin Activity open.
    state.activity.open = true;
    state.activity.pinned = true;
    state.activity.collapsed = false;

    // Shrink the conversation viewport below header + 1 row above composer.
    state.activity.sync_constraints(400.0, 180.0, false);
    assert!(
        state.activity.collapsed,
        "narrow/short viewport must auto-collapse Activity"
    );
    assert!(
        state.activity.pinned,
        "auto-collapse must preserve pinned state"
    );

    // Expand in a spacious viewport, then deliver a PermissionRequested event.
    state.activity.expand();
    assert!(!state.activity.collapsed);
    state.apply_event(env(
        "s1",
        10,
        ServerEvent::PermissionRequested {
            request_id: "perm-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "cargo test".to_string(),
            detail: "{}".to_string(),
            details: None,
        },
    ));
    state
        .activity
        .sync_constraints(800.0, 720.0, !state.pending_approvals.is_empty());
    assert!(
        state.activity.collapsed,
        "pending permission decision must auto-collapse pinned Activity"
    );
    assert!(state.activity.pinned);
    assert_eq!(state.right_pane.active_tab, previous_tab);
    assert_eq!(state.composer_text, original_draft);

    // Escape on transient (unpinned) Activity closes it and returns focus to trigger
    // without cancelling a running turn.
    state.streaming = true;
    state.activity.open = true;
    state.activity.pinned = false;
    state.activity.collapsed = false;
    state.input_focus = InputFocus::ActivityPanel;
    assert!(state.handle_activity_escape());
    assert!(!state.activity.open);
    assert!(!state.activity.pinned);
    assert_eq!(state.input_focus, InputFocus::ActivityTrigger);
    assert!(
        state.streaming,
        "Escape on transient Activity must not cancel a running turn"
    );
    assert_eq!(state.composer_text, original_draft);
}

#[test]
fn activity_priority_hiding_cost_label_and_session_switch_reset() {
    use zeal_gui::state::{
        ActivityAction, ActivityRow, ActivityState, ActivityStatusKind, format_elapsed,
    };

    let mut state = session_state();
    // Absent/empty session sections are hidden, while LinkPr stays offered.
    let initial_rows = state.activity_rows();
    assert!(
        initial_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::LinkPr))
    );
    assert!(
        !initial_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Changes { .. }))
    );
    assert!(
        !initial_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Subagent { .. }))
    );
    assert!(
        !initial_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Tasks { .. }))
    );
    assert!(
        !initial_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Verification { .. }))
    );
    assert!(
        !initial_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::ContextAndUsage { .. }))
    );
    assert_eq!(state.activity_status().0, ActivityStatusKind::Idle);

    // Running turn shows Working + recorded elapsed time.
    let start = std::time::Instant::now();
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::UserMessage {
            content: "run tests".to_string(),
        },
    ));
    state.turn_started_at = Some(start);
    let rows = state.activity_rows_at(start + std::time::Duration::from_secs(134));
    assert!(rows.iter().any(|r| matches!(
        r,
        ActivityRow::Status {
            kind: ActivityStatusKind::Working,
            elapsed_secs: Some(134),
            ..
        }
    )));
    assert_eq!(format_elapsed(134), "2m 14s");

    // Verification failure outranks Working.
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::VerificationFailed {
            hook: "cargo-test".to_string(),
            attempt: 1,
            max_attempts: 2,
            feedback: "1 failed".to_string(),
        },
    ));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Failed);

    // Pending approval outranks Failure and Working.
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::PermissionRequested {
            request_id: "p1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "cargo test".to_string(),
            detail: "{}".to_string(),
            details: None,
        },
    ));
    assert_eq!(
        state.activity_status().0,
        ActivityStatusKind::WaitingApproval
    );

    // Changes, subagents, tasks, verification, and Est. cost usage appear when evidence exists.
    let cmd = state.request_changes(None);
    let ClientCommand::GetSessionChanges { generation, .. } = cmd else {
        panic!("expected GetSessionChanges");
    };
    state.apply_event(global_env(ServerEvent::SessionChanges {
        session_id: "s1".to_string(),
        generation,
        checkout: SessionCheckoutIdentity {
            mode: CheckoutMode::Worktree,
            worktree_id: Some("wt-1".to_string()),
            path: Some("E:\\repo-wt".to_string()),
            branch: Some("fix-timeout".to_string()),
            base_oid: Some("abc".to_string()),
            unborn: false,
            baseline_known: true,
        },
        status: SessionChangesStatus::Summary {
            files: vec![SessionChangeEntry {
                path: "src/lib.rs".to_string(),
                old_path: None,
                kind: ChangeFileKind::Modified,
                untracked: false,
                index_only: false,
                added_lines: Some(12),
                removed_lines: Some(4),
                unavailable: None,
                attribution: ChangeAttribution::ChangedDuringSession,
            }],
            partial: false,
        },
    }));
    state.left_pane.upsert_subagent(SubagentSummary {
        agent_id: "agent-1".to_string(),
        parent_agent_id: None,
        session_id: "s1".to_string(),
        backend: BackendKind::Claude,
        model: None,
        acp_agent: None,
        worktree_id: None,
        branch: Some("reviewer".to_string()),
        autonomy_mode: AutonomyMode::Supervised,
        status: zeal_protocol::SubagentStatus::Failed,
        prompt: "Review diff".to_string(),
        summary: None,
        error: Some("lint failed".to_string()),
        diff_stat: None,
        plan: Vec::new(),
        recent_activity: Vec::new(),
        created_at: 1,
        finished_at: Some(2),
    });
    state.left_pane.set_tasks(vec![
        TaskSummary {
            id: "t1".to_string(),
            workspace_root: "E:\\repo".to_string(),
            prompt: "a".to_string(),
            backend: None,
            acp_agent: None,
            isolation: TaskIsolation::Worktree,
            autonomy_mode: AutonomyMode::Supervised,
            status: TaskStatus::Done,
            session_id: Some("s1".to_string()),
            worktree_id: None,
            error: None,
            created_at: 1,
            finished_at: None,
        },
        TaskSummary {
            id: "t2".to_string(),
            workspace_root: "E:\\repo".to_string(),
            prompt: "b".to_string(),
            backend: None,
            acp_agent: None,
            isolation: TaskIsolation::Worktree,
            autonomy_mode: AutonomyMode::Supervised,
            status: TaskStatus::Running,
            session_id: Some("s1".to_string()),
            worktree_id: None,
            error: None,
            created_at: 1,
            finished_at: None,
        },
    ]);
    state.context_gauge.window_tokens = 200_000;
    state.apply_event(env(
        "s1",
        4,
        ServerEvent::UsageUpdated {
            input_tokens: Some(80_000),
            cached_tokens: None,
            output_tokens: Some(4_000),
            cost_micros: Some(840_000),
            context_window_tokens: None,
        },
    ));
    let rich_rows = state.activity_rows();
    assert!(rich_rows.iter().any(|r| matches!(
        r,
        ActivityRow::Changes {
            file_count: 1,
            added_lines: 12,
            removed_lines: 4,
            ..
        }
    )));
    assert!(rich_rows.iter().any(|r| matches!(
        r,
        ActivityRow::Subagent {
            agent_id,
            status: zeal_protocol::SubagentStatus::Failed,
            ..
        } if agent_id == "agent-1"
    )));
    assert!(rich_rows.iter().any(|r| matches!(
        r,
        ActivityRow::Tasks {
            completed: 1,
            total: 2,
            failed: 0
        }
    )));
    assert!(rich_rows.iter().any(|r| matches!(
        r,
        ActivityRow::ContextAndUsage {
            estimated_cost_label: Some(label),
            context_percent: Some(42),
            ..
        } if label == "Est. cost $0.84"
    )));

    // Multi-step turn usage updates accumulate session cost to match TurnSummary instead of overwriting.
    state.apply_event(env(
        "s1",
        5,
        ServerEvent::UsageUpdated {
            input_tokens: Some(82_000),
            cached_tokens: None,
            output_tokens: Some(2_000),
            cost_micros: Some(10_000),
            context_window_tokens: None,
        },
    ));
    state.apply_event(env(
        "s1",
        6,
        ServerEvent::UsageUpdated {
            input_tokens: Some(84_000),
            cached_tokens: None,
            output_tokens: Some(2_000),
            cost_micros: Some(20_000),
            context_window_tokens: None,
        },
    ));
    let summed_rows = state.activity_rows();
    assert!(
        summed_rows.iter().any(|r| matches!(
            r,
            ActivityRow::ContextAndUsage {
                estimated_cost_label: Some(label),
                ..
            } if label == "Est. cost $0.87"
        )),
        "expected accumulated session cost $0.87, got {summed_rows:?}"
    );

    // Keep Activity pinned across session switch; session-scoped evidence resets immediately.
    state.activity.open = true;
    state.activity.pinned = true;
    state.activity.collapsed = false;
    state.select_session("s2".to_string());
    assert!(state.activity.open && state.activity.pinned && !state.activity.collapsed);
    assert!(state.latest_verification.is_none());
    assert!(state.turn_started_at.is_none());
    let s2_rows = state.activity_rows();
    assert!(
        !s2_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Changes { .. }))
    );
    assert!(
        !s2_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Subagent { .. }))
    );
    assert!(
        !s2_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Tasks { .. }))
    );
    assert!(
        !s2_rows
            .iter()
            .any(|r| matches!(r, ActivityRow::Verification { .. }))
    );

    // Narrow 1080px window with both panes open keeps Activity width clamped inside conversation.
    let (left_w, right_w) = compute_pane_widths(1080.0, true, true);
    let conversation_w = 1080.0 - left_w - right_w - 16.0;
    let pop_w = ActivityState::popover_width(conversation_w);
    assert!(pop_w > 0.0 && pop_w <= 320.0 && pop_w < conversation_w);
    assert!(conversation_w >= 440.0);

    // OpenReview navigates to Diffs without losing composer draft.
    state.composer_text = "keep draft".to_string();
    let _ = state.apply_activity_action(ActivityAction::OpenReview);
    assert!(state.right_pane_open);
    assert_eq!(state.right_pane.active_tab, RightPaneTab::Diffs);
    assert_eq!(state.composer_text, "keep draft");
}

#[test]
fn activity_keyboard_toggle_pin_collapse_escape_and_close_transitions() {
    let mut state = session_state();
    // Closed -> toggle opens & focuses panel.
    let _ = state.toggle_activity();
    assert!(state.activity.is_expanded());
    assert!(!state.activity.pinned);
    assert_eq!(state.key_target(), KeyTarget::ActivityPanel);

    // Pin keeps panel open on Escape, only returning focus to trigger.
    state.toggle_activity_pin();
    assert!(state.activity.pinned);
    assert!(state.handle_activity_escape());
    assert!(state.activity.is_expanded());
    assert_eq!(state.key_target(), KeyTarget::ActivityTrigger);

    // Collapse retains pinned state.
    state.input_focus = InputFocus::ActivityPanel;
    state.collapse_activity();
    assert!(state.activity.open);
    assert!(state.activity.collapsed);
    assert!(state.activity.pinned);
    assert_eq!(state.key_target(), KeyTarget::ActivityTrigger);

    // Toggle while collapsed re-expands and focuses panel.
    let _ = state.toggle_activity();
    assert!(state.activity.is_expanded());
    assert!(state.activity.pinned);
    assert_eq!(state.key_target(), KeyTarget::ActivityPanel);

    // Linked pull requests surface in Activity rows with state/CI labels (never green for unavailable).
    {
        use zeal_gui::state::ActivityRow;
        use zeal_protocol::{
            PullChecksState, PullKey, PullLink, PullLookupOutcome, PullMetadata, PullRecord,
            PullSource, PullState,
        };

        let pulls_cmd = state.request_pulls(false);
        let ClientCommand::GetSessionPulls { generation, .. } = pulls_cmd else {
            panic!("expected GetSessionPulls");
        };
        state.apply_event(global_env(ServerEvent::SessionPulls {
            session_id: "s1".to_string(),
            generation,
            discovery_enabled: false,
            origin: Some(("P541M".to_string(), "zeal".to_string())),
            branch: Some("feat/activity".to_string()),
            pulls: vec![
                PullRecord {
                    link: PullLink {
                        key: PullKey {
                            owner: "P541M".to_string(),
                            repo: "zeal".to_string(),
                            number: 94,
                        },
                        first_seq: 1,
                        source: PullSource::Manual,
                    },
                    metadata: Some(PullMetadata {
                        title: "Session activity panel".to_string(),
                        head_branch: "feat/activity".to_string(),
                        base_branch: "main".to_string(),
                        state: PullState::Open,
                        checks: PullChecksState::Unavailable,
                        checked_at_unix: 100,
                        stale: false,
                    }),
                    outcome: Some(PullLookupOutcome::Ok),
                    url: "https://github.com/P541M/zeal/pull/94".to_string(),
                },
                PullRecord {
                    link: PullLink {
                        key: PullKey {
                            owner: "P541M".to_string(),
                            repo: "zeal".to_string(),
                            number: 95,
                        },
                        first_seq: 2,
                        source: PullSource::BranchConfirmed,
                    },
                    metadata: Some(PullMetadata {
                        title: "Track session PRs".to_string(),
                        head_branch: "feat/prs".to_string(),
                        base_branch: "main".to_string(),
                        state: PullState::Merged,
                        checks: PullChecksState::Passed,
                        checked_at_unix: 200,
                        stale: true,
                    }),
                    outcome: Some(PullLookupOutcome::Offline),
                    url: "https://github.com/P541M/zeal/pull/95".to_string(),
                },
            ],
            suggestions: Vec::new(),
            discovery_outcome: None,
        }));
        let pr_rows: Vec<_> = state
            .activity_rows()
            .into_iter()
            .filter_map(|r| match r {
                ActivityRow::PullRequest(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(pr_rows.len(), 2);
        assert_eq!(pr_rows[0].number, 94);
        assert_eq!(pr_rows[0].status_label, "Open");
        assert!(!pr_rows[0].status_label.contains("CI passed"));
        assert_eq!(pr_rows[0].url, "https://github.com/P541M/zeal/pull/94");
        assert_eq!(pr_rows[1].number, 95);
        assert_eq!(pr_rows[1].status_label, "Merged · CI passed · Stale");
    }

    // Triggering LinkPull opens the Link PR input and routes keyboard focus to it.
    // Unpin first so transient Activity dismisses cleanly to reveal the Link PR input.
    state.toggle_activity_pin();
    state.open_activity();
    assert!(!state.activity.pinned);
    let _ = state.apply_activity_action(zeal_gui::state::ActivityAction::LinkPull);
    assert!(state.link_pr_open);
    assert_eq!(state.key_target(), KeyTarget::LinkPrInput);
    assert!(!state.activity.open);
    // The form lives in Review, so a hidden form takes no keys.
    assert!(state.right_pane_open);
    assert!(state.right_pane.is_showing_tab(RightPaneTab::Diffs));
    state.toggle_right_pane();
    assert_ne!(state.key_target(), KeyTarget::LinkPrInput);

    // Prepare PR leaves the head to core, which reads the real checkout, so a branch
    // remembered from an earlier pull request lookup can not pick the target.
    state.pull_branch = Some("stale/branch".to_string());
    assert!(matches!(
        state.open_prepare_pr().as_slice(),
        [ClientCommand::BuildPullDraft {
            head_branch: None,
            ..
        }]
    ));
    // Link PR from the draft view goes back to the form.
    state.open_link_pr();
    assert!(state.active_review().is_none());
    assert_eq!(state.key_target(), KeyTarget::LinkPrInput);
    state.close_link_pr();

    // Explicit close clears open, pinned, and collapsed, restoring trigger focus.
    state.open_activity();
    state.close_activity();
    assert!(!state.activity.open);
    assert!(!state.activity.pinned);
    assert!(!state.activity.collapsed);
    assert_eq!(state.key_target(), KeyTarget::ActivityTrigger);
}

#[test]
fn activity_trigger_label_compact_width_and_terminal_shortcut() {
    use zeal_gui::state::{
        ACTIVITY_PREFERRED_WIDTH_PX, ActivityAction, ActivityRow, ActivityState, ActivityStatusKind,
    };

    // Compact popover width is strictly narrower than the old 320px width and fits at 1080px.
    let (left_w, right_w) = compute_pane_widths(1080.0, true, true);
    let conversation_w = 1080.0 - left_w - right_w - 16.0;
    let pop_w = ActivityState::popover_width(conversation_w);
    assert_eq!(pop_w, ACTIVITY_PREFERRED_WIDTH_PX);
    assert!(pop_w < 300.0 && pop_w < conversation_w);

    let mut state = session_state();
    let t0 = std::time::Instant::now();

    // Accessible label includes state and elapsed time across idle, working, failed, and cancelled.
    assert_eq!(state.activity_status().0, ActivityStatusKind::Idle);
    let idle_label = state.activity_trigger_label_at(t0);
    assert!(idle_label.contains("Activity") && idle_label.contains("Idle"));

    state.apply_event(env(
        "s1",
        1,
        ServerEvent::UserMessage {
            content: "check build".to_string(),
        },
    ));
    state.turn_started_at = Some(t0);
    let working_label = state.activity_trigger_label_at(t0 + std::time::Duration::from_secs(134));
    assert!(working_label.contains("Working"));
    assert!(working_label.contains("2m 14s"));

    state.apply_event(env(
        "s1",
        2,
        ServerEvent::VerificationFailed {
            hook: "cargo-test".to_string(),
            attempt: 1,
            max_attempts: 2,
            feedback: "1 failed".to_string(),
        },
    ));
    let failed_label = state.activity_trigger_label_at(t0 + std::time::Duration::from_secs(140));
    assert!(failed_label.contains("Failed"));
    state.latest_verification = None;

    state.apply_event(env(
        "s1",
        3,
        ServerEvent::UserMessage {
            content: "retry".to_string(),
        },
    ));
    state.apply_event(env("s1", 4, ServerEvent::TurnCancelled));
    let cancelled_label = state.activity_trigger_label_at(t0 + std::time::Duration::from_secs(150));
    assert!(cancelled_label.contains("Cancelled"));

    // Toggle open and closed with the right pane closed and open.
    state.right_pane_open = false;
    let _ = state.toggle_activity();
    assert!(state.activity.is_expanded());
    let _ = state.toggle_activity();
    assert!(!state.activity.is_expanded());

    state.right_pane_open = true;
    let _ = state.toggle_activity();
    assert!(state.activity.is_expanded());
    let _ = state.toggle_activity();
    assert!(!state.activity.is_expanded());

    // Outside click dismisses transient Activity without stealing focus moved to Composer.
    let _ = state.toggle_activity();
    assert!(state.activity.is_expanded());
    state.focus_composer();
    assert!(state.dismiss_transient_activity());
    assert!(!state.activity.open);
    assert_eq!(state.input_focus, InputFocus::Composer);

    // Terminal row appears for an active workspace, initially not running.
    assert!(
        state
            .activity_rows()
            .iter()
            .any(|r| matches!(r, ActivityRow::Terminal { running: false }))
    );

    // First activation closes Activity (even when pinned), expands right pane, focuses Terminal,
    // preserves composer draft & existing tabs, and emits one StartTerminal command.
    state.composer_text = "keep this draft".to_string();
    state.right_pane.open_tab(RightPaneTab::Files);
    state.right_pane_open = false;
    state.toggle_activity_pin();
    assert!(state.activity.is_expanded() && state.activity.pinned);

    let first_cmd = state.open_terminal_from_activity(30, 100);
    assert!(!state.activity.open && !state.activity.pinned);
    assert!(state.right_pane_open);
    assert_eq!(state.right_pane.active_tab, RightPaneTab::Terminal);
    assert_eq!(state.input_focus, InputFocus::Terminal);
    assert_eq!(state.key_target(), KeyTarget::Terminal);
    assert_eq!(state.composer_text, "keep this draft");
    assert_eq!(state.right_pane.count_tabs_of_kind(RightPaneTab::Files), 1);
    assert_eq!(
        state.right_pane.count_tabs_of_kind(RightPaneTab::Terminal),
        1
    );
    assert!(matches!(
        first_cmd,
        Some(ClientCommand::StartTerminal {
            ref session_id,
            cols: 100,
            rows: 30,
        }) if session_id == "s1"
    ));
    assert!(
        state
            .activity_rows()
            .iter()
            .any(|r| matches!(r, ActivityRow::Terminal { running: true }))
    );

    // Repeated activation (even from another tab with right pane collapsed) focuses the existing
    // terminal without spawning extra tabs or extra StartTerminal commands.
    state.right_pane.open_tab(RightPaneTab::Files);
    state.right_pane_open = false;
    state.open_activity();
    let second_cmd = state.apply_activity_action(ActivityAction::OpenTerminal);
    assert!(second_cmd.is_none());
    assert!(!state.activity.open);
    assert!(state.right_pane_open);
    assert_eq!(state.right_pane.active_tab, RightPaneTab::Terminal);
    assert_eq!(state.input_focus, InputFocus::Terminal);
    assert_eq!(
        state.right_pane.count_tabs_of_kind(RightPaneTab::Terminal),
        1
    );
}

#[test]
fn drafts_follow_tab_ids() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    let tab_a = state.right_pane.open_new_tab(RightPaneTab::SideChat);
    let thread_a = state
        .right_pane
        .side(tab_a)
        .and_then(|s| s.thread_id.clone())
        .expect("tab A thread_id");
    {
        let a = state.right_pane.side_mut(tab_a).expect("tab A");
        a.draft = "First tab draft".to_string();
        a.scroll_offset = 42;
    }
    state.attach_side_files_for_tab(tab_a, vec![std::path::PathBuf::from("src/lib.rs")]);

    let tab_b = state.right_pane.open_new_tab(RightPaneTab::SideChat);
    let thread_b = state
        .right_pane
        .side(tab_b)
        .and_then(|s| s.thread_id.clone())
        .expect("tab B thread_id");
    assert_ne!(thread_a, thread_b);
    let b = state.right_pane.side(tab_b).expect("tab B");
    assert!(b.draft.is_empty() && b.attachments.is_empty());

    // Deliver A's question and answer while B has focus.
    state.apply_event(env(
        "s1",
        20,
        ServerEvent::SideChatQuestion {
            content: "Question for A".to_string(),
            fresh: false,
            thread_id: Some(thread_a.clone()),
            quote: None,
            target: None,
        },
    ));
    assert!(state.right_pane.is_any_side_chat_busy());
    assert_eq!(state.right_pane.busy_side_chat_tab(), Some(tab_a));
    // B can still edit its own draft while A is running.
    state.right_pane.side_mut(tab_b).expect("tab B").draft = "Draft in B".to_string();
    state.apply_event(env(
        "s1",
        21,
        ServerEvent::SideChatAnswer {
            question_seq: 20,
            content: "Answer for A".to_string(),
            error: None,
        },
    ));
    assert!(
        state
            .right_pane
            .side(tab_b)
            .expect("tab B")
            .entries
            .is_empty()
    );
    assert_eq!(
        state.right_pane.side(tab_a).expect("tab A").entries[0].answer,
        Some(Ok("Answer for A".to_string()))
    );

    // Switching back to A preserves draft, attachment, and scroll offset.
    state.right_pane.activate_tab_id(tab_a);
    let a = state.right_pane.side(tab_a).expect("tab A");
    assert_eq!(a.draft, "First tab draft");
    assert_eq!(a.attachments.len(), 1);
    assert_eq!(a.scroll_offset, 42);

    // Start another question in A, close A, and ensure late reply is never donated to B.
    state.apply_event(env(
        "s1",
        22,
        ServerEvent::SideChatQuestion {
            content: "In-flight in A".to_string(),
            fresh: false,
            thread_id: Some(thread_a),
            quote: None,
            target: None,
        },
    ));
    assert_eq!(
        state
            .right_pane
            .side(tab_a)
            .expect("tab A")
            .running_question_seq(),
        Some(22)
    );
    state.right_pane.close_tab_id(tab_a);
    state.apply_event(env(
        "s1",
        23,
        ServerEvent::SideChatAnswer {
            question_seq: 22,
            content: "Late reply from closed A".to_string(),
            error: None,
        },
    ));
    assert!(
        state
            .right_pane
            .side(tab_b)
            .expect("tab B")
            .entries
            .is_empty()
    );
    assert_eq!(
        state.right_pane.side(tab_b).expect("tab B").draft,
        "Draft in B"
    );

    // Concurrent Files tabs correlate async responses by session + tab + request_id.
    let f1 = state.right_pane.open_new_tab(RightPaneTab::Files);
    let f2 = state.right_pane.open_new_tab(RightPaneTab::Files);
    let c1 = state
        .right_pane
        .files_mut(f1)
        .unwrap()
        .read_page("s1", "a.rs".to_string(), 1);
    let c1 = state.track_file_command(Some(f1), c1);
    let c2 = state
        .right_pane
        .files_mut(f2)
        .unwrap()
        .read_page("s1", "b.rs".to_string(), 1);
    let c2 = state.track_file_command(Some(f2), c2);
    let r1 = match c1 {
        ClientCommand::ReadWorkspaceFile { request_id, .. } => request_id,
        other => panic!("expected ReadWorkspaceFile, got {other:?}"),
    };
    let r2 = match c2 {
        ClientCommand::ReadWorkspaceFile { request_id, .. } => request_id,
        other => panic!("expected ReadWorkspaceFile, got {other:?}"),
    };
    assert_ne!(r1, r2);
    // Deliver r2 then r1; each lands strictly in its owning tab.
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "b.rs".to_string(),
        start_line: 1,
        total_lines: 1,
        truncated: false,
        content: "fn b() {}".to_string(),
        request_id: r2,
    }));
    state.apply_event(global_env(ServerEvent::WorkspaceFileContent {
        session_id: "s1".to_string(),
        path: "a.rs".to_string(),
        start_line: 1,
        total_lines: 1,
        truncated: false,
        content: "fn a() {}".to_string(),
        request_id: r1,
    }));
    assert_eq!(
        state.right_pane.files(f1).unwrap().open_path.as_deref(),
        Some("a.rs")
    );
    assert_eq!(
        state.right_pane.files(f2).unwrap().open_path.as_deref(),
        Some("b.rs")
    );

    // Confirming CloseRunningSideChat emits CancelSideChat with the exact sequence.
    let cancel_cmds = PendingConfirmation::CloseRunningSideChat {
        session_id: "s1".to_string(),
        tab_id: tab_b,
        question_seq: 99,
    }
    .into_commands();
    assert_eq!(
        cancel_cmds,
        vec![ClientCommand::CancelSideChat {
            session_id: "s1".to_string(),
            question_seq: Some(99),
        }]
    );
}

#[test]
fn active_tab_stays_visible() {
    use zeal_gui::right_pane::{tab_strip_offset, tab_strip_viewport_width};

    let mut right = zeal_gui::right_pane::RightPaneState::default();
    let _files = right.open_new_tab(RightPaneTab::Files);
    let side1 = right.open_new_tab(RightPaneTab::SideChat);
    let third = right.open_new_tab(RightPaneTab::SideChat);

    let side2_entry = right
        .tab_entries
        .iter()
        .copied()
        .find(|e| e.id == third)
        .expect("Side Chat 2 entry");
    let label = right.tab_display_label(side2_entry);
    assert_eq!(label, "Side Chat 2");

    // Closing the first Side Chat never renumbers the second.
    right.close_tab_id(side1);
    assert_eq!(right.tab_display_label(side2_entry), "Side Chat 2");

    // At 365 px total right-pane width, reserve overflow + `+` before measuring strip.
    let overflow_left = tab_strip_viewport_width(365.0, false);
    assert!(overflow_left < 365.0);
    let widths = [120.0, 120.0, 120.0];
    let gap = 4.0;
    let third_start = 120.0 + gap + 120.0 + gap;
    let third_end = third_start + widths[2];
    let offset = tab_strip_offset(overflow_left, third_start..third_end, 0.0);
    let close_right = third_end - offset;
    assert!(
        close_right <= overflow_left,
        "{close_right} > {overflow_left}"
    );
    let visible_left = third_start - offset;
    assert!(visible_left >= 0.0);

    // Duplicate open filenames disambiguate with the shortest parent path.
    let f1 = right.open_new_tab(RightPaneTab::Files);
    let f2 = right.open_new_tab(RightPaneTab::Files);
    right.files_mut(f1).unwrap().open_path = Some("crates/alpha/Cargo.toml".to_string());
    right.files_mut(f2).unwrap().open_path = Some("crates/beta/Cargo.toml".to_string());
    let e1 = *right.tab_entries.iter().find(|e| e.id == f1).unwrap();
    let e2 = *right.tab_entries.iter().find(|e| e.id == f2).unwrap();
    assert_eq!(right.tab_display_label(e1), "alpha/Cargo.toml");
    assert_eq!(right.tab_display_label(e2), "beta/Cargo.toml");
}

#[test]
fn split_thresholds() {
    use zeal_gui::right_pane::{RightPaneState, can_show_split};

    let split = |w: f32, currently_split: bool| {
        can_show_split(RightPaneTab::Files, RightPaneTab::Diffs, w, currently_split)
    };
    assert!(!split(711.0, false));
    assert!(split(712.0, false));
    assert!(split(688.0, true));
    assert!(!split(687.0, true));

    let mut right = RightPaneState::default();
    let files = right.open_new_tab(RightPaneTab::Files);
    let review = right.open_new_tab(RightPaneTab::Diffs);
    assert_eq!(right.visible_pair(711.0), (Some(review), None));
    assert_eq!(right.visible_pair(712.0), (Some(files), Some(review)));
    // Hysteresis keeps the pair visible down to 688 px and collapses at 687 px.
    assert_eq!(right.visible_pair(688.0), (Some(files), Some(review)));
    assert_eq!(right.visible_pair(687.0), (Some(review), None));
    // Re-widening restores the retained pair.
    assert_eq!(right.visible_pair(720.0), (Some(files), Some(review)));

    // Focusing the partner keeps left/right order stable.
    right.activate_tab_id(files);
    assert_eq!(right.visible_pair(720.0), (Some(files), Some(review)));

    // Selecting a third tab replaces only the focused side (files).
    let term = right.open_new_tab(RightPaneTab::Terminal);
    assert_eq!(right.visible_pair(720.0), (Some(term), Some(review)));

    // Explicit Single view persists through resizing.
    right.set_single_view(true);
    assert_eq!(right.visible_pair(1200.0), (Some(term), None));
    right.set_single_view(false);
    assert_eq!(right.visible_pair(1200.0), (Some(term), Some(review)));

    // Closing one visible tab leaves the survivor single without immediately re-pairing.
    right.close_tab_id(term);
    assert_eq!(right.visible_pair(1200.0), (Some(review), None));

    // Reopening a partner restores splitting automatically.
    let term2 = right.open_new_tab(RightPaneTab::Terminal);
    assert_eq!(right.visible_pair(1200.0), (Some(review), Some(term2)));
}

#[test]
fn split_menu_modes_checks_and_keyboard_navigation() {
    use zeal_gui::right_pane::{
        RightPaneState, SplitMenuAction, can_show_split, split_required_width,
    };

    let mut right = RightPaneState::default();
    let files = right.open_new_tab(RightPaneTab::Files);
    let review = right.open_new_tab(RightPaneTab::Diffs);
    // Wide enough to split Files + Review side by side, then focus Files.
    assert_eq!(right.visible_pair(800.0), (Some(files), Some(review)));
    right.activate_tab_id(files);
    assert_eq!(right.visible_pair(800.0), (Some(files), Some(review)));

    // Exactly one check marks the active pair ("Split with Review"), not Single view.
    right.toggle_split_menu_for_width(800.0);
    assert!(right.split_menu_open);
    let items = right.split_menu_items(800.0);
    assert_eq!(items.len(), 2);
    assert_eq!(items.iter().filter(|i| i.active).count(), 1);
    assert_eq!(items[0].action, SplitMenuAction::SingleView);
    assert!(!items[0].active);
    assert!(items[0].enabled);
    assert_eq!(items[1].action, SplitMenuAction::SplitWith(review));
    assert!(items[1].active);
    assert!(items[1].enabled);
    assert_eq!(items[1].required_width, None);
    assert_eq!(right.split_menu_selected, 1);

    // Choosing Single view leaves only the focused tool visible, retains both tabs, and closes menu.
    assert!(right.activate_split_menu_action(SplitMenuAction::SingleView, 800.0));
    assert!(!right.split_menu_open);
    assert_eq!(right.active_tab_id, Some(files));
    assert_eq!(right.tab_entries.len(), 2);
    assert_eq!(right.visible_pair(800.0), (Some(files), None));

    // Reopening menu in Single view moves the single check to "Single view".
    right.toggle_split_menu_for_width(800.0);
    let items = right.split_menu_items(800.0);
    assert_eq!(items.iter().filter(|i| i.active).count(), 1);
    assert!(items[0].active);
    assert!(!items[1].active);
    assert!(items[1].enabled);
    assert_eq!(right.split_menu_selected, 0);

    // Choosing Split with Review brings Files and Review side by side and closes menu.
    assert!(right.activate_split_menu_action(SplitMenuAction::SplitWith(review), 800.0));
    assert!(!right.split_menu_open);
    assert_eq!(right.active_tab_id, Some(files));
    assert_eq!(right.visible_pair(800.0), (Some(files), Some(review)));

    // Focusing the right partner and choosing the already-active pair keeps order stable and closes.
    right.activate_tab_id(review);
    assert_eq!(right.visible_pair(800.0), (Some(files), Some(review)));
    right.toggle_split_menu_for_width(800.0);
    assert!(right.activate_split_menu_action(SplitMenuAction::SplitWith(files), 800.0));
    assert!(!right.split_menu_open);
    assert_eq!(right.active_tab_id, Some(review));
    assert_eq!(right.visible_pair(800.0), (Some(files), Some(review)));

    // Switching to another partner keeps focus and retains all open tabs.
    right.activate_tab_id(files);
    let term = right.open_new_tab(RightPaneTab::Terminal);
    right.activate_tab_id(files);
    right.split_with(term);
    assert_eq!(right.visible_pair(800.0), (Some(files), Some(term)));
    let items = right.split_menu_items(800.0);
    assert_eq!(items.iter().filter(|i| i.active).count(), 1);
    assert!(
        items
            .iter()
            .any(|i| i.action == SplitMenuAction::SplitWith(term) && i.active)
    );
    assert!(right.activate_split_menu_action(SplitMenuAction::SplitWith(review), 800.0));
    assert_eq!(right.visible_pair(800.0), (Some(files), Some(review)));
    assert_eq!(right.active_tab_id, Some(files));
    assert_eq!(right.tab_entries.len(), 3);

    // Resizing below exit threshold collapses split; disabled partner reports the exact enter threshold.
    assert_eq!(right.visible_pair(687.0), (Some(files), None));
    assert_eq!(right.visible_pair(711.0), (Some(files), None));
    assert!(!can_show_split(
        RightPaneTab::Files,
        RightPaneTab::Diffs,
        711.0,
        false
    ));
    let expected_req = split_required_width(RightPaneTab::Files, RightPaneTab::Diffs, false);
    assert_eq!(expected_req, 712.0);
    let narrow_items = right.split_menu_items(711.0);
    assert_eq!(narrow_items.iter().filter(|i| i.active).count(), 1);
    assert!(narrow_items[0].active);
    let review_item = narrow_items
        .iter()
        .find(|i| i.action == SplitMenuAction::SplitWith(review))
        .expect("review item");
    assert!(!review_item.active);
    assert!(!review_item.enabled);
    assert_eq!(review_item.required_width, Some(712.0));
    // Disabled partner action is rejected and keeps menu open.
    right.toggle_split_menu_for_width(711.0);
    assert!(!right.activate_split_menu_action(SplitMenuAction::SplitWith(review), 711.0));
    assert!(right.split_menu_open);

    // Keyboard navigation skips disabled rows, Escape dismisses without changing layout.
    right.move_split_menu_selection(1, 711.0);
    let term_idx = narrow_items
        .iter()
        .position(|i| i.action == SplitMenuAction::SplitWith(term))
        .expect("term item");
    // Files (320) + Terminal (320) + gutter (8) + spare (24) = 672 <= 711, so Terminal IS enabled.
    assert_eq!(right.split_menu_selected, term_idx);
    assert!(right.close_split_menu());
    assert!(!right.split_menu_open);
    assert_eq!(right.visible_pair(711.0), (Some(files), None));

    // Reopen and commit via keyboard selection.
    right.toggle_split_menu_for_width(711.0);
    right.move_split_menu_selection(1, 711.0);
    assert!(right.activate_split_menu_selection(711.0));
    assert!(!right.split_menu_open);
    assert_eq!(right.visible_pair(711.0), (Some(files), Some(term)));
}

#[test]
fn terminal_cells_are_independent() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state.right_pane_open = true;

    let t1 = state.right_pane.open_new_tab(RightPaneTab::Terminal);
    let t2 = state.right_pane.open_new_tab(RightPaneTab::Terminal);
    let k1 = state.right_pane.terminal_key_for_tab("s1", t1).expect("k1");
    let k2 = state.right_pane.terminal_key_for_tab("s1", t2).expect("k2");
    assert_ne!(k1, k2);

    state.right_pane.open_terminal(&k1, 24, 80);
    state.right_pane.open_terminal(&k2, 24, 80);

    // Distinct cell sizes resize independently, and unchanged sizes emit no resize.
    assert!(matches!(
        state.right_pane.resize_terminal_cell("s1", t1, 20, 60),
        Some(ClientCommand::ResizeTerminal { session_id, cols: 60, rows: 20 }) if session_id == k1
    ));
    assert_eq!(
        state.right_pane.resize_terminal_cell("s1", t1, 20, 60),
        None
    );
    assert!(matches!(
        state.right_pane.resize_terminal_cell("s1", t2, 30, 90),
        Some(ClientCommand::ResizeTerminal { session_id, cols: 90, rows: 30 }) if session_id == k2
    ));
    let left_grid = state.right_pane.terminal_for_session(&k1).unwrap().size();
    let right_grid = state.right_pane.terminal_for_session(&k2).unwrap().size();
    assert_ne!(left_grid, right_grid);

    // Output streams stay isolated.
    state
        .right_pane
        .apply_terminal_output(&k1, 1, 1, "LEFT_OUT");
    state
        .right_pane
        .apply_terminal_output(&k2, 1, 1, "RIGHT_OUT");
    let text1 = state
        .right_pane
        .terminal_for_session(&k1)
        .unwrap()
        .visible_lines()
        .join("\n");
    let text2 = state
        .right_pane
        .terminal_for_session(&k2)
        .unwrap()
        .visible_lines()
        .join("\n");
    assert!(text1.contains("LEFT_OUT"));
    assert!(!text1.contains("RIGHT_OUT"));
    assert!(text2.contains("RIGHT_OUT"));

    // Input targets only the focused terminal tab.
    state.right_pane.activate_tab_id(t1);
    assert_eq!(
        state.active_terminal_session_key().as_deref(),
        Some(k1.as_str())
    );
    state.right_pane.activate_tab_id(t2);
    assert_eq!(
        state.active_terminal_session_key().as_deref(),
        Some(k2.as_str())
    );

    // Closing t2 leaves t1 intact.
    state.right_pane.close_tab_id(t2);
    assert!(state.right_pane.terminal_for_session(&k1).is_some());

    // Browser stays visible & watched when paired on the unfocused side of a split.
    let browser = state.right_pane.open_new_tab(RightPaneTab::Browser);
    let (l, r) = state.right_pane.visible_pair(800.0);
    assert!(l == Some(browser) || r == Some(browser));
    // Focus t1 while Browser remains visible as the partner.
    state.right_pane.activate_tab_id(t1);
    assert_eq!(state.visible_browser_session(), Some("s1"));
    // Collapsing below split threshold hides Browser and stops watching it.
    let _ = state.right_pane.visible_pair(400.0);
    assert_eq!(state.visible_browser_session(), None);
}

#[test]
fn files_follow_cell_width() {
    use zeal_gui::right_pane::files_shows_tree_and_code;

    let tree_and_code = |w: f32| files_shows_tree_and_code(w, true);
    assert!(!tree_and_code(487.0));
    assert!(tree_and_code(488.0));
    assert!(!files_shows_tree_and_code(640.0, false));

    let mut right = zeal_gui::right_pane::RightPaneState::default();
    let fid = right.open_new_tab(RightPaneTab::Files);
    let files = right.files_mut(fid).expect("files tab");
    files.expanded_dirs.insert("crates".to_string());
    files.tree_scroll_offset = 180;
    files.apply_file_content(
        "Cargo.toml".to_string(),
        1,
        3,
        false,
        "key_one = \"a_very_long_toml_value_that_should_not_lose_line_numbers\"\nkey_two = \"b\"\nkey_three = \"c\"\n".to_string(),
    );
    files.select_lines(2, 3);

    // Compact toggle at 365 px switches to code view and back while preserving
    // expansion, tree scroll, wider layout preference, and source line mention.
    files.compact_show_code = true;
    assert!(!tree_and_code(365.0));
    assert_eq!(
        files.format_line_range_mention().as_deref(),
        Some("@Cargo.toml:2-3")
    );
    let rows = files.display_rows(20, &FilesConfig::default());
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].line, 1);
    assert_eq!(rows[1].line, 2);

    files.compact_show_code = false;
    assert!(files.explorer_open);
    assert!(files.expanded_dirs.contains("crates"));
    assert_eq!(files.tree_scroll_offset, 180);
    assert_eq!(files.selected_lines, Some((2, 3)));
}

#[test]
fn open_side_chat_preserves_main() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state.composer_text = "Unsent main draft".to_string();
    state.streaming = true;
    state.apply_event(env(
        "s1",
        5,
        ServerEvent::UserMessage {
            content: "Original main message with @Cargo.toml".to_string(),
        },
    ));
    let main_before = (
        state.composer_text.clone(),
        state.attached_files.clone(),
        state.streaming,
        state.blocks.len(),
    );

    let tab_id = state.open_side_from_message(5, None);
    let main_after = (
        state.composer_text.clone(),
        state.attached_files.clone(),
        state.streaming,
        state.blocks.len(),
    );
    assert_eq!(main_after, main_before);
    assert_eq!(state.right_pane.active_tab_id, Some(tab_id));
    assert_eq!(state.key_target(), KeyTarget::SideChat);

    let side = state.right_pane.side(tab_id).expect("new Side Chat tab");
    assert_eq!(
        side.quote.as_deref(),
        Some("Original main message with @Cargo.toml")
    );
    assert_eq!(side.source_seq, Some(5));
    // Nothing was sent automatically.
    assert!(side.entries.is_empty());
    assert!(!side.pending_send);

    // Excerpt can be removed cleanly without affecting main chat.
    state.right_pane.side_mut(tab_id).unwrap().quote = None;
    assert_eq!(state.right_pane.side(tab_id).unwrap().quote, None);
    assert_eq!(state.composer_text, "Unsent main draft");

    // Back to source returns focus to the main pane (Composer in Standard,
    // Conversation in Vim) and finds the exact block index.
    assert_eq!(state.return_to_source_message(5), Some(0));
    assert_eq!(state.key_target(), KeyTarget::Composer);
    state.shortcuts = zeal_gui::shortcuts::Shortcuts::from_config(
        zeal_gui::shortcuts::Preset::Vim,
        &std::collections::BTreeMap::new(),
    );
    assert_eq!(state.return_to_source_message(5), Some(0));
    assert_eq!(state.key_target(), KeyTarget::Conversation);
    // Missing source leaves focus, scroll, and reveal state untouched.
    assert_eq!(state.return_to_source_message(999), None);
    assert_eq!(state.key_target(), KeyTarget::Conversation);
}

#[test]
fn side_chat_back_to_source_uses_seq_and_handles_missing_source() {
    use std::time::Duration;
    use zeal_gui::state::SOURCE_HIGHLIGHT_DURATION;

    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state.apply_event(env(
        "s1",
        10,
        ServerEvent::UserMessage {
            content: "Repeated message".to_string(),
        },
    ));
    state.apply_event(env(
        "s1",
        11,
        ServerEvent::TokenDelta {
            text: "Repeated message".to_string(),
        },
    ));
    state.apply_event(env("s1", 12, ServerEvent::TurnCompleted));
    state.apply_event(env(
        "s1",
        20,
        ServerEvent::UserMessage {
            content: "Repeated message".to_string(),
        },
    ));

    // Open side chat targeting the second identical user message (seq 20), not seq 10 or 11.
    let tab_id = state.open_side_from_message(20, None);
    {
        let side = state.right_pane.side_mut(tab_id).unwrap();
        side.draft = "Keep this draft".to_string();
        side.source_notice = Some("Old notice".to_string());
    }
    state.chat_scroll_state.pin_to_bottom();
    state.shortcuts = zeal_gui::shortcuts::Shortcuts::from_config(
        zeal_gui::shortcuts::Preset::Vim,
        &std::collections::BTreeMap::new(),
    );

    // Reveal finds exact index 2 (seq 20), unpins bottom scroll, focuses conversation,
    // and keeps side draft + quote + source metadata intact while clearing old notice.
    assert_eq!(state.return_side_tab_to_source(tab_id), Some(2));
    assert_eq!(state.focused_message_seq, Some(20));
    assert_eq!(state.pending_source_reveal_seq, Some(20));
    assert_eq!(state.highlighted_source_seq, Some(20));
    assert!(!state.chat_scroll_state.pinned_to_bottom);
    assert_eq!(state.key_target(), KeyTarget::Conversation);
    let side = state.right_pane.side(tab_id).unwrap();
    assert_eq!(side.draft, "Keep this draft");
    assert_eq!(side.quote.as_deref(), Some("Repeated message"));
    assert_eq!(side.source_seq, Some(20));
    assert_eq!(side.source_session_id.as_deref(), Some("s1"));
    assert_eq!(side.source_notice, None);

    // Highlight fades out when motion is enabled, and stays static under reduced motion.
    let start = state.highlighted_source_at.unwrap();
    assert_eq!(state.source_highlight_opacity(20, start), Some(1.0));
    let mid = start + SOURCE_HIGHLIGHT_DURATION / 2;
    let mid_alpha = state.source_highlight_opacity(20, mid).unwrap();
    assert!(mid_alpha > 0.0 && mid_alpha < 1.0);
    assert_eq!(
        state.source_highlight_opacity(
            20,
            start + SOURCE_HIGHLIGHT_DURATION + Duration::from_millis(1)
        ),
        None
    );
    state.appearance.reduced_motion = true;
    assert_eq!(
        state.source_highlight_opacity(
            20,
            start + SOURCE_HIGHLIGHT_DURATION + Duration::from_secs(10)
        ),
        Some(1.0)
    );
    state.appearance.reduced_motion = false;

    // Missing source in same session: does not steal focus from Side Chat or jump/unpin.
    state.clear_source_reveal();
    state.chat_scroll_state.pin_to_bottom();
    state.input_focus = zeal_gui::actions::InputFocus::SideChatInput;
    state.right_pane.side_mut(tab_id).unwrap().source_seq = Some(999);
    assert_eq!(state.return_side_tab_to_source(tab_id), None);
    assert_eq!(state.key_target(), KeyTarget::SideChat);
    assert_eq!(state.pending_source_reveal_seq, None);
    assert!(state.chat_scroll_state.pinned_to_bottom);
    let side = state.right_pane.side(tab_id).unwrap();
    assert_eq!(
        side.source_notice.as_deref(),
        Some("Original message is no longer in this conversation.")
    );
    assert_eq!(side.draft, "Keep this draft");
    assert_eq!(side.quote.as_deref(), Some("Repeated message"));

    // Originating session mismatch: explains instead of jumping to another conversation's seq.
    state.active_session_id = Some("s2".to_string());
    state.right_pane.side_mut(tab_id).unwrap().source_seq = Some(20);
    state.right_pane.side_mut(tab_id).unwrap().source_session_id = Some("s1".to_string());
    assert_eq!(state.return_side_tab_to_source(tab_id), None);
    assert_eq!(state.key_target(), KeyTarget::SideChat);
    assert_eq!(state.pending_source_reveal_seq, None);
    assert_eq!(
        state
            .right_pane
            .side(tab_id)
            .unwrap()
            .source_notice
            .as_deref(),
        Some("Original message belongs to another conversation.")
    );
}

#[test]
fn live_task_plan_subagent_cards_and_activity_priority() {
    use zeal_gui::actions::PendingConfirmation;
    use zeal_gui::state::{ActivityAction, ActivityRow, ActivityStatusKind, ChatBlock};
    use zeal_protocol::{PlanEntry, PlanEntryStatus, SubagentStatus};

    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());

    // 1. Structured plan updates produce discrete counts with zero percentages,
    // and auto-collapse when an approval arrives.
    assert!(state.session_plan.is_empty());
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::PlanUpdated {
            explanation: Some("Executing checklist".to_string()),
            entries: vec![
                PlanEntry {
                    content: "Inspect protocol".to_string(),
                    status: PlanEntryStatus::Completed,
                    active_form: None,
                },
                PlanEntry {
                    content: "Wire daemon".to_string(),
                    status: PlanEntryStatus::InProgress,
                    active_form: Some("Wiring daemon".to_string()),
                },
                PlanEntry {
                    content: "Run tests".to_string(),
                    status: PlanEntryStatus::Pending,
                    active_form: None,
                },
            ],
        },
    ));
    let summary = state.session_plan.summary_label().expect("summary");
    assert_eq!(summary, "1 of 3 steps · Wiring daemon");
    assert!(!summary.contains('%'));
    state.toggle_session_plan();
    assert!(state.session_plan.expanded);

    // Plan appears in Activity rows.
    assert!(state.activity_rows().iter().any(|r| matches!(
        r,
        ActivityRow::Plan {
            completed: 1,
            total: 3,
            failed: 0,
            ..
        }
    )));

    // 2. Subagent cards deduplicate across live updates and replay, and auto-expand on failure.
    let running_agent = SubagentSummary {
        agent_id: "ag-1".to_string(),
        parent_agent_id: None,
        session_id: "s1".to_string(),
        backend: BackendKind::Codex,
        model: Some("o4-mini".to_string()),
        acp_agent: None,
        worktree_id: Some("wt-1".to_string()),
        branch: Some("zeal/s1/wt-1".to_string()),
        autonomy_mode: AutonomyMode::AutoWorkspace,
        status: SubagentStatus::Running,
        prompt: "Audit authentication".to_string(),
        summary: None,
        error: None,
        diff_stat: None,
        plan: Vec::new(),
        recent_activity: Vec::new(),
        created_at: 100,
        finished_at: None,
    };
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::SubagentUpdated {
            agent: running_agent.clone(),
        },
    ));
    let mut failed_agent = running_agent;
    failed_agent.status = SubagentStatus::Failed;
    failed_agent.error = Some("exit code 1".to_string());
    failed_agent.finished_at = Some(105);
    state.apply_event(global_env(ServerEvent::SubagentList {
        session_id: Some("s1".to_string()),
        agents: vec![failed_agent],
    }));

    let card_count = state
        .blocks
        .iter()
        .filter(|b| matches!(b, ChatBlock::SubagentCard { agent_id, .. } if agent_id == "ag-1"))
        .count();
    assert_eq!(card_count, 1, "subagent card must be deduplicated");
    assert!(state.blocks.iter().any(|b| matches!(
        b,
        ChatBlock::SubagentCard {
            agent_id,
            expanded: true
        } if agent_id == "ag-1"
    )));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Failed);

    // 3. Pending approval outranks failure and auto-collapses the plan strip.
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::PermissionRequested {
            request_id: "req-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "run_shell".to_string(),
            summary: "cargo test".to_string(),
            detail: "cargo test".to_string(),
            details: None,
        },
    ));
    assert!(!state.session_plan.expanded);
    assert_eq!(
        state.activity_status().0,
        ActivityStatusKind::WaitingApproval
    );

    // 4. Targeted StopAgent confirmation emits CancelAgent (not CancelTurn).
    let cmds = PendingConfirmation::StopAgent {
        session_id: "s1".to_string(),
        agent_id: "ag-1".to_string(),
    }
    .into_commands();
    assert_eq!(
        cmds,
        vec![ClientCommand::CancelAgent {
            session_id: "s1".to_string(),
            agent_id: "ag-1".to_string(),
        }]
    );

    // 5. ActivityAction::CancelAgent emits targeted CancelAgent.
    assert_eq!(
        state.apply_activity_action(ActivityAction::CancelAgent {
            session_id: "s1".to_string(),
            agent_id: "ag-1".to_string(),
        }),
        Some(ClientCommand::CancelAgent {
            session_id: "s1".to_string(),
            agent_id: "ag-1".to_string(),
        })
    );

    // 6. Session switch clears session plan and session subagents; TurnCancelled is tracked.
    state.select_session("s2".to_string());
    assert!(state.session_plan.is_empty());
    assert!(state.session_subagents.is_empty());
    state.apply_event(env("s2", 1, ServerEvent::TurnCancelled));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Cancelled);

    // 7. New turn (UserMessage) and PermissionResolved reset turn_outcome accurately.
    state.apply_event(env(
        "s2",
        2,
        ServerEvent::UserMessage {
            content: "retry".to_string(),
        },
    ));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Working);
    state.apply_event(env(
        "s2",
        3,
        ServerEvent::PermissionRequested {
            request_id: "req-2".to_string(),
            session_id: "s2".to_string(),
            tool_name: "run_shell".to_string(),
            summary: "cargo check".to_string(),
            detail: "cargo check".to_string(),
            details: None,
        },
    ));
    assert_eq!(
        state.activity_status().0,
        ActivityStatusKind::WaitingApproval
    );
    state.apply_event(env(
        "s2",
        4,
        ServerEvent::PermissionResolved {
            request_id: "req-2".to_string(),
            decision: zeal_protocol::PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        },
    ));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Working);

    // 8. Cross-session FocusAgent closes unpinned Activity popover and preserves focused_agent_id
    // across SessionCreated replay while clearing stale plan/subagents/turn_outcome.
    state.activity.open = true;
    state.activity.pinned = false;
    state.apply_activity_action(ActivityAction::FocusAgent("ag-1".to_string()));
    assert_eq!(state.active_session_id.as_deref(), Some("s1"));
    assert!(!state.activity.open);
    assert_eq!(state.focused_agent_id.as_deref(), Some("ag-1"));

    // Replay of s1 clears stale plan/subagents/turn_outcome while keeping focused_agent_id.
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::PlanUpdated {
            explanation: None,
            entries: vec![PlanEntry {
                content: "stale".to_string(),
                status: PlanEntryStatus::Pending,
                active_form: None,
            }],
        },
    ));
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "s1".to_string(),
        },
    ));
    assert!(state.session_plan.is_empty());
    assert!(state.session_subagents.is_empty());
    assert_eq!(
        state.turn_outcome,
        zeal_gui::activity_model::SessionTurnOutcome::Idle
    );
    assert_eq!(state.focused_agent_id.as_deref(), Some("ag-1"));
}

#[test]
fn review_ignores_old_generation() {
    use zeal_gui::state::ActivityAction;
    use zeal_protocol::{
        CheckRunDetail, ChecksPage, GitHubAccountSummary, JobLogExcerpt, PullChecksState, PullKey,
        PullLink, PullLookupOutcome, PullMetadata, PullRecord, PullSource, PullState,
        ReviewSection, ReviewTarget,
    };

    let mut state = GuiState::new("C:/repo".to_string());
    state.select_session("s1".to_string());
    state.composer_text = "keep my composer draft".to_string();

    // Configure a connected GitHub account with read access.
    state.apply_event(global_env(ServerEvent::GitHubAccounts {
        accounts: vec![GitHubAccountSummary {
            account_id: "acct-1".to_string(),
            label: "octocat".to_string(),
            read_configured: true,
            read_login: Some("octocat".to_string()),
            read_verified_at_unix: Some(1_700_000_000),
            write_configured: false,
            write_login: None,
            write_verified_at_unix: None,
            write_repos: Vec::new(),
            identity_matched: false,
            disconnected: false,
            last_error: None,
        }],
        error: None,
    }));

    // Link two repos that share PR #7.
    let key_a = PullKey {
        owner: "A".to_string(),
        repo: "repo".to_string(),
        number: 7,
    };
    let key_b = PullKey {
        owner: "B".to_string(),
        repo: "repo".to_string(),
        number: 7,
    };
    let ClientCommand::GetSessionPulls {
        generation: pulls_gen,
        ..
    } = state.request_pulls(false)
    else {
        panic!("expected GetSessionPulls");
    };
    state.apply_event(global_env(ServerEvent::SessionPulls {
        session_id: "s1".to_string(),
        generation: pulls_gen,
        discovery_enabled: false,
        origin: Some(("A".to_string(), "repo".to_string())),
        branch: Some("feat/review".to_string()),
        pulls: vec![
            PullRecord {
                link: PullLink {
                    key: key_a.clone(),
                    first_seq: 1,
                    source: PullSource::Manual,
                },
                metadata: Some(PullMetadata {
                    title: "Repo A PR".to_string(),
                    head_branch: "feat/a".to_string(),
                    base_branch: "main".to_string(),
                    state: PullState::Open,
                    checks: PullChecksState::Failed,
                    checked_at_unix: 1_700_000_010,
                    stale: false,
                }),
                outcome: Some(PullLookupOutcome::Ok),
                url: key_a.canonical_url(),
            },
            PullRecord {
                link: PullLink {
                    key: key_b.clone(),
                    first_seq: 2,
                    source: PullSource::Manual,
                },
                metadata: Some(PullMetadata {
                    title: "Repo B PR".to_string(),
                    head_branch: "feat/b".to_string(),
                    base_branch: "main".to_string(),
                    state: PullState::Open,
                    checks: PullChecksState::Passed,
                    checked_at_unix: 1_700_000_020,
                    stale: false,
                }),
                outcome: Some(PullLookupOutcome::Ok),
                url: key_b.canonical_url(),
            },
        ],
        suggestions: Vec::new(),
        discovery_outcome: None,
    }));

    // Establish prior #24 right-pane state (two tabs split, Diffs active with local selection).
    state.right_pane_open = true;
    let files_tab_id = state.right_pane.open_new_tab(RightPaneTab::Files);
    let diffs_tab_id = state.right_pane.open_new_tab(RightPaneTab::Diffs);
    state.right_pane.split_with(files_tab_id);
    state.right_pane.activate_tab_id(diffs_tab_id);
    state
        .right_pane
        .active_diffs_mut()
        .apply_diff("wt-1".to_string(), sample_diff_files("h1", "h2"));
    state
        .right_pane
        .active_diffs_mut()
        .set_hunk_accepted("h2", false);
    state.input_focus = InputFocus::SideChatInput;

    let prior_tab_id = state.right_pane.active_tab_id;
    let prior_split = state.right_pane.split_pair;
    let prior_focus = state.input_focus;

    // 1. Open repo A/repo#7, switch to B/repo#7, deliver A's late response -> ignored.
    let cmds_a = state.open_pull_review(key_a.clone());
    let (req_a, gen_a, target_a) = match cmds_a.first() {
        Some(ClientCommand::GetPullReviewDetails {
            request_id,
            generation,
            target,
            ..
        }) => (*request_id, *generation, target.clone()),
        other => panic!("expected GetPullReviewDetails for A, got {other:?}"),
    };
    assert_eq!(target_a.pull, key_a);

    let cmds_b = state.open_pull_review(key_b.clone());
    let (req_b, gen_b, target_b) = match cmds_b.first() {
        Some(ClientCommand::GetPullReviewDetails {
            request_id,
            generation,
            target,
            ..
        }) => (*request_id, *generation, target.clone()),
        other => panic!("expected GetPullReviewDetails for B, got {other:?}"),
    };
    assert_ne!(gen_a, gen_b);
    assert_eq!(target_b.pull, key_b);

    let before_reply = state.active_review().cloned();
    assert!(before_reply.is_some());

    // Deliver A's late response (wrong generation and wrong repo).
    state.apply_event(global_env(ServerEvent::PullReviewDetails {
        request_id: req_a,
        generation: gen_a,
        target: target_a.clone(),
        resolved_head_sha: Some("sha-a-111".to_string()),
        section: ReviewSection::Checks,
        checks: Some(Box::new(ChecksPage {
            page: 1,
            per_page: 50,
            has_more: false,
            truncated: false,
            check_runs: vec![CheckRunDetail {
                id: 10,
                name: "ci-a".to_string(),
                provider: Some("GitHub Actions".to_string()),
                status: "completed".to_string(),
                conclusion: Some("failure".to_string()),
                summary: Some("A failed".to_string()),
                annotations: Vec::new(),
                workflow_name: Some("CI".to_string()),
                run_id: Some(100),
                run_attempt: Some(1),
                job_id: Some(200),
                failed_step: Some("test".to_string()),
                log_available: true,
                safe_url: Some("https://github.com/A/repo/runs/10".to_string()),
            }],
            legacy_statuses: Vec::new(),
            unmatched_jobs: Vec::new(),
        })),
        discussion: None,
        failure: None,
        message: None,
        safe_url: Some(key_a.canonical_url()),
        fetched_at_unix: 1_700_000_050,
    }));
    assert_eq!(state.active_review(), before_reply.as_ref());

    // Deliver B's valid response on head sha-b-111.
    state.apply_event(global_env(ServerEvent::PullReviewDetails {
        request_id: req_b,
        generation: gen_b,
        target: target_b.clone(),
        resolved_head_sha: Some("sha-b-111".to_string()),
        section: ReviewSection::Checks,
        checks: Some(Box::new(ChecksPage {
            page: 1,
            per_page: 50,
            has_more: false,
            truncated: false,
            check_runs: vec![CheckRunDetail {
                id: 20,
                name: "ci-b".to_string(),
                provider: Some("GitHub Actions".to_string()),
                status: "completed".to_string(),
                conclusion: Some("failure".to_string()),
                summary: Some("B failed".to_string()),
                annotations: Vec::new(),
                workflow_name: Some("CI".to_string()),
                run_id: Some(300),
                run_attempt: Some(1),
                job_id: Some(400),
                failed_step: Some("lint".to_string()),
                log_available: true,
                safe_url: Some("https://github.com/B/repo/runs/20".to_string()),
            }],
            legacy_statuses: Vec::new(),
            unmatched_jobs: Vec::new(),
        })),
        discussion: None,
        failure: None,
        message: None,
        safe_url: Some(key_b.canonical_url()),
        fetched_at_unix: 1_700_000_060,
    }));
    assert_eq!(
        state
            .active_review()
            .and_then(|r| r.resolved_head_sha.as_deref()),
        Some("sha-b-111")
    );

    // 2. Head SHA change: stale log excerpt for old head SHA must be ignored.
    let log_cmd = state
        .request_job_log_excerpt(300, 1, 400)
        .expect("should request job log");
    let ClientCommand::GetPullJobLogExcerpt {
        request_id: log_req,
        generation: log_gen,
        ..
    } = log_cmd
    else {
        panic!("expected GetPullJobLogExcerpt");
    };

    // Refresh delivers a newer head SHA sha-b-222.
    let refresh_cmd = state.refresh_pull_review().expect("should refresh");
    let ClientCommand::GetPullReviewDetails {
        request_id: req_b2,
        generation: gen_b2,
        ..
    } = refresh_cmd
    else {
        panic!("expected GetPullReviewDetails");
    };
    state.apply_event(global_env(ServerEvent::PullReviewDetails {
        request_id: req_b2,
        generation: gen_b2,
        target: target_b.clone(),
        resolved_head_sha: Some("sha-b-222".to_string()),
        section: ReviewSection::Checks,
        checks: Some(Box::new(ChecksPage {
            page: 1,
            per_page: 50,
            has_more: false,
            truncated: false,
            check_runs: Vec::new(),
            legacy_statuses: Vec::new(),
            unmatched_jobs: Vec::new(),
        })),
        discussion: None,
        failure: None,
        message: None,
        safe_url: Some(key_b.canonical_url()),
        fetched_at_unix: 1_700_000_070,
    }));
    let after_head_change = state.active_review().cloned();

    // Deliver late log excerpt for old SHA sha-b-111 (even matching target & old gen).
    state.apply_event(global_env(ServerEvent::PullJobLogExcerpt {
        request_id: log_req,
        generation: log_gen,
        target: target_b.clone(),
        head_sha: "sha-b-111".to_string(),
        job_id: 400,
        excerpt: Some(Box::new(JobLogExcerpt {
            run_id: 300,
            run_attempt: 1,
            job_id: 400,
            text: "stale old-head log".to_string(),
            line_count: 1,
            truncated: false,
            redacted: false,
        })),
        failure: None,
        message: None,
        safe_url: None,
    }));
    assert_eq!(state.active_review(), after_head_change.as_ref());

    // Even if a reply carries the new generation but the old head SHA, drop it!
    state.apply_event(global_env(ServerEvent::PullJobLogExcerpt {
        request_id: 999,
        generation: gen_b2,
        target: target_b.clone(),
        head_sha: "sha-b-111".to_string(),
        job_id: 400,
        excerpt: Some(Box::new(JobLogExcerpt {
            run_id: 300,
            run_attempt: 1,
            job_id: 400,
            text: "wrong head log".to_string(),
            line_count: 1,
            truncated: false,
            redacted: false,
        })),
        failure: None,
        message: None,
        safe_url: None,
    }));
    assert_eq!(state.active_review(), after_head_change.as_ref());

    // 3. Account disconnect clears private details/logs, shows Reconnect state, preserves #95 links.
    state.apply_event(global_env(ServerEvent::GitHubAccounts {
        accounts: vec![GitHubAccountSummary {
            account_id: "acct-1".to_string(),
            label: "octocat".to_string(),
            read_configured: false,
            read_login: None,
            read_verified_at_unix: None,
            write_configured: false,
            write_login: None,
            write_verified_at_unix: None,
            write_repos: Vec::new(),
            identity_matched: false,
            disconnected: true,
            last_error: Some("token revoked".to_string()),
        }],
        error: None,
    }));
    let disconnected_state = state
        .active_review()
        .cloned()
        .expect("review remains open with reconnect");
    assert!(disconnected_state.disconnected);
    assert!(disconnected_state.checks.page.is_none());
    assert!(disconnected_state.discussion.page.is_none());
    assert!(disconnected_state.job_logs.is_empty());
    assert!(disconnected_state.resolved_head_sha.is_none());
    assert_eq!(
        state.pulls.len(),
        2,
        "durable #95 PullKey links must stay intact"
    );

    // Late reply after disconnect is ignored.
    state.apply_event(global_env(ServerEvent::PullReviewDetails {
        request_id: req_b2,
        generation: gen_b2,
        target: target_b.clone(),
        resolved_head_sha: Some("sha-b-333".to_string()),
        section: ReviewSection::Checks,
        checks: None,
        discussion: None,
        failure: None,
        message: Some("late after disconnect".to_string()),
        safe_url: None,
        fetched_at_unix: 1_700_000_080,
    }));
    assert_eq!(state.active_review(), Some(&disconnected_state));

    // Reconnect account and re-open via ActivityAction::ReviewPull.
    state.apply_event(global_env(ServerEvent::GitHubAccounts {
        accounts: vec![GitHubAccountSummary {
            account_id: "acct-1".to_string(),
            label: "octocat".to_string(),
            read_configured: true,
            read_login: Some("octocat".to_string()),
            read_verified_at_unix: Some(1_700_000_090),
            write_configured: false,
            write_login: None,
            write_verified_at_unix: None,
            write_repos: Vec::new(),
            identity_matched: false,
            disconnected: false,
            last_error: None,
        }],
        error: None,
    }));
    let cmd_via_activity = state
        .apply_activity_action(ActivityAction::ReviewPull(key_b.clone()))
        .expect("ReviewPull should request details");
    let ClientCommand::GetPullReviewDetails {
        request_id: req_b3,
        generation: gen_b3,
        target: target_b3,
        ..
    } = cmd_via_activity
    else {
        panic!("expected GetPullReviewDetails from ReviewPull");
    };
    assert_eq!(
        target_b3,
        ReviewTarget {
            session_id: "s1".to_string(),
            account_id: "acct-1".to_string(),
            pull: key_b.clone(),
        }
    );

    // 4. Unlink PR -> private data cleared, marked unlinked, late reply ignored.
    state.apply_event(global_env(ServerEvent::SessionPullsUpdated {
        session_id: "s1".to_string(),
        links: vec![PullLink {
            key: key_a.clone(),
            first_seq: 1,
            source: PullSource::Manual,
        }],
        discovery_enabled: false,
    }));
    let unlinked_state = state
        .active_review()
        .cloned()
        .expect("review remains open as unlinked");
    assert!(unlinked_state.unlinked);
    assert!(unlinked_state.checks.page.is_none());
    assert!(unlinked_state.discussion.page.is_none());
    assert!(unlinked_state.job_logs.is_empty());

    state.apply_event(global_env(ServerEvent::PullReviewDetails {
        request_id: req_b3,
        generation: gen_b3,
        target: target_b3,
        resolved_head_sha: Some("sha-b-444".to_string()),
        section: ReviewSection::Checks,
        checks: None,
        discussion: None,
        failure: None,
        message: Some("late after unlink".to_string()),
        safe_url: None,
        fetched_at_unix: 1_700_000_100,
    }));
    assert_eq!(state.active_review(), Some(&unlinked_state));

    // 5. Escape closes Review and restores prior #24 tab, split, diff selection, focus & composer.
    assert!(state.handle_pull_review_escape());
    assert!(state.active_review().is_none());
    assert_eq!(state.right_pane.active_tab_id, prior_tab_id);
    assert_eq!(state.right_pane.split_pair, prior_split);
    assert_eq!(state.input_focus, prior_focus);
    assert!(state.right_pane.active_diffs().is_hunk_accepted("h1"));
    assert!(!state.right_pane.active_diffs().is_hunk_accepted("h2"));
    assert_eq!(state.composer_text, "keep my composer draft");
}

#[test]
fn composer_separates_default_requested_and_reported_model() {
    use zeal_protocol::{
        AdvertisedModel, ModelCatalog, ModelIdentity, ModelReport, ProviderModels,
    };

    let mut state = session_state();
    state.active_backend = BackendKind::Claude;
    state.model = None;
    state.provider_models = vec![ProviderModels {
        backend: BackendKind::Claude,
        llm_provider: None,
        account: None,
        catalog: ModelCatalog::Live {
            models: vec![
                AdvertisedModel {
                    id: "claude-sonnet-4-6".to_string(),
                    display_name: "Claude Sonnet 4.6".to_string(),
                    description: String::new(),
                    is_default: false,
                    reasoning_efforts: vec![
                        "low".to_string(),
                        "medium".to_string(),
                        "high".to_string(),
                    ],
                    default_reasoning_effort: None,
                    input_modalities: Vec::new(),
                    context_window_tokens: None,
                },
                AdvertisedModel {
                    id: "claude-opus-4-6".to_string(),
                    display_name: "Claude Opus 4.6".to_string(),
                    description: String::new(),
                    is_default: false,
                    reasoning_efforts: vec![
                        "low".to_string(),
                        "medium".to_string(),
                        "high".to_string(),
                        "xhigh".to_string(),
                    ],
                    default_reasoning_effort: None,
                    input_modalities: Vec::new(),
                    context_window_tokens: None,
                },
            ],
        },
    }];

    // 1. Default (no report)
    assert_eq!(state.model_identity(), ModelIdentity::Default);
    let t = state.model_trigger();
    assert_eq!(t.name, "Claude (default)");
    assert_eq!(t.note, None);
    assert!(t.tooltip.contains("Provider default."));

    // 2. DefaultConfirmed (provider reported a model while selection is None)
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 1,
                backend: BackendKind::Claude,
                requested: None,
                model: "claude-sonnet-4-6-20260514".to_string(),
            },
        },
    ));
    assert_eq!(
        state.model_identity(),
        ModelIdentity::DefaultConfirmed {
            model: "claude-sonnet-4-6-20260514"
        }
    );
    let t = state.model_trigger();
    assert_eq!(t.name, "Claude Sonnet 4.6");
    assert_eq!(t.note.as_deref(), Some("default"));
    assert!(t.tooltip.contains("claude-sonnet-4-6-20260514"));
    // Provider report must never overwrite state.model.
    assert_eq!(state.model, None);
    // Side chat shows selection only, never the main-session report.
    let side_tab = state.right_pane.open_new_tab(RightPaneTab::SideChat);
    let side = state.side_chat_model_trigger(side_tab);
    assert_eq!(side.name, "Claude (default)");
    assert_eq!(side.note, None);
    assert!(side.tooltip.contains("API models only"));

    // 3. Requested (user switches to an explicit model before any report for it)
    state.apply_event(global_env(ServerEvent::SessionUpdated {
        account: None,
        session_id: "s1".to_string(),
        autonomy_mode: AutonomyMode::Supervised,
        active_backend: BackendKind::Claude,
        model: Some("opus".to_string()),
        acp_agent: None,
        reasoning_effort: None,
    }));
    assert_eq!(
        state.model_identity(),
        ModelIdentity::Requested { model: "opus" }
    );
    let t = state.model_trigger();
    assert_eq!(t.name, "opus");
    assert_eq!(t.note, None);
    assert!(t.tooltip.contains("Not confirmed yet"));

    // 4. AnsweredBy (alias resolved to concrete ID)
    state.apply_event(env(
        "s1",
        4,
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 3,
                backend: BackendKind::Claude,
                requested: Some("opus".to_string()),
                model: "claude-opus-4-6".to_string(),
            },
        },
    ));
    assert_eq!(
        state.model_identity(),
        ModelIdentity::AnsweredBy {
            requested: "opus",
            model: "claude-opus-4-6"
        }
    );
    let t = state.model_trigger();
    assert_eq!(t.name, "opus");
    assert_eq!(t.note.as_deref(), Some("→ claude-opus-4-6"));
    assert!(t.tooltip.contains("The next turn requests `opus`"));

    // 5. Confirmed (exact/dated match)
    state.apply_event(global_env(ServerEvent::SessionUpdated {
        account: None,
        session_id: "s1".to_string(),
        autonomy_mode: AutonomyMode::Supervised,
        active_backend: BackendKind::Claude,
        model: Some("claude-opus-4-6".to_string()),
        acp_agent: None,
        reasoning_effort: None,
    }));
    state.apply_event(env(
        "s1",
        6,
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 5,
                backend: BackendKind::Claude,
                requested: Some("claude-opus-4-6".to_string()),
                model: "claude-opus-4-6-20260514".to_string(),
            },
        },
    ));
    assert_eq!(
        state.model_identity(),
        ModelIdentity::Confirmed {
            model: "claude-opus-4-6-20260514"
        }
    );
    let t = state.model_trigger();
    assert_eq!(t.name, "Claude Opus 4.6");
    assert_eq!(t.note, None);
    assert!(
        t.tooltip
            .contains("Last answered by `claude-opus-4-6-20260514`")
    );

    // 6. Report arriving while streaming keeps the assistant block open.
    state.apply_event(env(
        "s1",
        7,
        ServerEvent::TokenDelta {
            text: "Hel".to_string(),
        },
    ));
    state.apply_event(env(
        "s1",
        8,
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 7,
                backend: BackendKind::Claude,
                requested: Some("claude-opus-4-6".to_string()),
                model: "claude-opus-4-6".to_string(),
            },
        },
    ));
    state.apply_event(env(
        "s1",
        9,
        ServerEvent::TokenDelta {
            text: "lo!".to_string(),
        },
    ));
    let assistant_blocks: Vec<(&str, bool)> = state
        .blocks
        .iter()
        .filter_map(|b| match b {
            zeal_gui::state::ChatBlock::Assistant {
                markdown,
                streaming,
                ..
            } => Some((markdown.as_str(), *streaming)),
            _ => None,
        })
        .collect();
    assert_eq!(assistant_blocks, vec![("Hello!", true)]);

    // 7. Replay order independence: old report arrives BEFORE SessionUpdated when
    // summary already holds the latest selection.
    state.model = Some("claude-sonnet-4-6".to_string());
    state.apply_event(env(
        "s1",
        10,
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 1,
                backend: BackendKind::Claude,
                requested: Some("claude-opus-4-6".to_string()),
                model: "claude-opus-4-6".to_string(),
            },
        },
    ));
    assert_eq!(
        state.model_identity(),
        ModelIdentity::Requested {
            model: "claude-sonnet-4-6"
        }
    );

    // 8. CommandRejected restores the previous backend/model selection.
    state.snapshot_backend();
    state.active_backend = BackendKind::Codex;
    state.model = Some("gpt-5.4".to_string());
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "turn active".to_string(),
    }));
    assert_eq!(state.active_backend, BackendKind::Claude);
    assert_eq!(state.model.as_deref(), Some("claude-sonnet-4-6"));

    // 9. new_session_command keeps None and custom IDs without using launch_model.
    state.setup.launch_model = Some("should-not-leak".to_string());
    state.model = None;
    assert!(matches!(
        state.new_session_command("C:\\repo".to_string()),
        zeal_protocol::ClientCommand::CreateSession { model: None, .. }
    ));
    state.model = Some("my-org/custom-model".to_string());
    assert!(matches!(
        state.new_session_command("C:\\repo".to_string()),
        zeal_protocol::ClientCommand::CreateSession {
            model: Some(ref m),
            ..
        } if m == "my-org/custom-model"
    ));

    // 10. Session switch clears model_report and resets context window on unknown/default.
    state.context_gauge.window_tokens = 1_000_000;
    state.model = None;
    state.sync_context_window_for_active_model();
    assert_eq!(state.context_gauge.window_tokens, 0);
    state.select_session("s2".to_string());
    assert_eq!(state.model_report, None);
}

#[test]
fn activity_distinguishes_interrupted_turn_from_cancellation() {
    use zeal_gui::state::ActivityStatusKind;
    use zeal_protocol::{
        TurnChangesSummary, TurnFailureKind, TurnOutcome, TurnSummary, TurnUsageSummary,
    };

    let make_summary = |turn_seq, outcome, reason: Option<&str>| TurnSummary {
        turn_seq,
        outcome,
        reason: reason.map(str::to_string),
        elapsed_ms: None,
        usage: TurnUsageSummary::default(),
        mutating_tool_calls: 0,
        changes: TurnChangesSummary::empty_turn_delta(),
        checks: Vec::new(),
        checkpoint_id: None,
        pre_shell_checkpoint_ids: Vec::new(),
        checkpoint_failed: None,
        pull_requests: Vec::new(),
        models: Vec::new(),
    };
    let interrupted = |turn_seq, kind, reason: &str| ServerEvent::TurnInterrupted {
        turn_seq,
        kind,
        reason: reason.to_string(),
        hint: None,
        reset_at_unix: None,
        has_partial_output: false,
        had_side_effects: false,
        ambiguous_tools: false,
        affected_tools: Vec::new(),
    };

    let mut state = GuiState::new("C:/repo".to_string());
    state.select_session("s1".to_string());

    // 1. Replayed/live TurnSummary::Interrupted maps to Interrupted (not Cancelled).
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::TurnSummary {
            summary: Box::new(make_summary(
                1,
                TurnOutcome::Interrupted,
                Some("daemon restarted"),
            )),
        },
    ));
    assert_eq!(
        state.activity_status(),
        (ActivityStatusKind::Interrupted, "Interrupted".to_string())
    );
    assert_eq!(ActivityStatusKind::Interrupted.label(), "Interrupted");

    // 2. AgentStateChanged("idle") preserves the interrupted outcome.
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::AgentStateChanged {
            state: "idle".to_string(),
        },
    ));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Interrupted);

    // 3. Subsequent turn start -> Working, TurnCompleted -> Idle clears stale Interrupted.
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::UserMessage {
            content: "try again".to_string(),
        },
    ));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Working);
    state.apply_event(env("s1", 4, ServerEvent::TurnCompleted));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Idle);

    // 4. TurnInterrupted without trailing TurnSummary preserves Interrupted for
    // Interrupted and DaemonRestarted, and clears streaming.
    for (seq, kind) in [
        (5, TurnFailureKind::Interrupted),
        (7, TurnFailureKind::DaemonRestarted),
    ] {
        state.apply_event(env(
            "s1",
            seq,
            ServerEvent::AgentStateChanged {
                state: "streaming".to_string(),
            },
        ));
        assert!(state.streaming);
        state.apply_event(env("s1", seq + 1, interrupted(seq, kind, "cut short")));
        assert!(!state.streaming);
        assert_eq!(
            state.activity_status(),
            (ActivityStatusKind::Interrupted, "Interrupted".to_string())
        );
    }

    // 5. TurnSummary::Completed also clears stale Interrupted to Idle.
    state.apply_event(env(
        "s1",
        9,
        ServerEvent::TurnSummary {
            summary: Box::new(make_summary(9, TurnOutcome::Completed, None)),
        },
    ));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Idle);

    // 6. TurnInterrupted with Auth / RateLimit / Other maps to Failed.
    for (seq, kind) in [
        (10, TurnFailureKind::Auth),
        (11, TurnFailureKind::RateLimit),
        (12, TurnFailureKind::Other),
    ] {
        state.apply_event(env("s1", seq, interrupted(seq, kind, "provider error")));
        assert_eq!(state.activity_status().0, ActivityStatusKind::Failed);
    }

    // 7. TurnSummary::Failed maps to Failed.
    state.apply_event(env(
        "s1",
        13,
        ServerEvent::TurnSummary {
            summary: Box::new(make_summary(13, TurnOutcome::Failed, Some("boom"))),
        },
    ));
    assert_eq!(state.activity_status().0, ActivityStatusKind::Failed);

    // 8. Deliberate cancellation stays Cancelled (both TurnCancelled and TurnSummary::Cancelled).
    state.apply_event(env("s1", 14, ServerEvent::TurnCancelled));
    assert_eq!(
        state.activity_status(),
        (ActivityStatusKind::Cancelled, "Cancelled".to_string())
    );
    state.apply_event(env(
        "s1",
        15,
        ServerEvent::TurnSummary {
            summary: Box::new(make_summary(15, TurnOutcome::Cancelled, None)),
        },
    ));
    assert_eq!(
        state.activity_status(),
        (ActivityStatusKind::Cancelled, "Cancelled".to_string())
    );
}

#[test]
fn side_model_choices_stay_in_their_thread() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    state.active_backend = BackendKind::Native;
    state.model = Some("anthropic/claude-sonnet-4-5".to_string());
    state.reasoning_effort = Some("low".to_string());
    state.streaming = true;

    let tab1 = state.right_pane.open_new_tab(RightPaneTab::SideChat);
    let tab2 = state.right_pane.open_new_tab(RightPaneTab::SideChat);

    let catalog = zeal_gui::models::curated_catalog(&state.available_backends, &[]);
    let model_b = catalog
        .iter()
        .find(|s| s.backend == BackendKind::Native && s.id.contains("gpt-5"))
        .expect("native openai model in catalog")
        .clone();

    state.select_side_model(tab1, &model_b).expect("select B");
    state.set_side_reasoning(tab1, Some(zeal_gui::models::ReasoningLevel::High));

    // Main session and streaming state are untouched; tab 2 still follows main A.
    assert_eq!(state.active_backend, BackendKind::Native);
    assert_eq!(state.model.as_deref(), Some("anthropic/claude-sonnet-4-5"));
    assert_eq!(state.reasoning_effort.as_deref(), Some("low"));
    assert!(state.streaming);
    assert_eq!(
        state.side_target(tab1).model.as_deref(),
        Some(model_b.id.as_str())
    );
    assert_eq!(
        state.side_target(tab1).reasoning_effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        state.side_target(tab2).model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );

    // Changing main (snapshot_backend pins open tabs first) keeps tab 1 on B and tab 2 on A.
    state.snapshot_backend();
    state.model = Some("gemini/gemini-2.5-pro".to_string());
    state.reasoning_effort = None;
    let tab3 = state.right_pane.open_new_tab(RightPaneTab::SideChat);

    assert_eq!(
        state.side_target(tab1).model.as_deref(),
        Some(model_b.id.as_str())
    );
    assert_eq!(
        state.side_target(tab2).model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    assert_eq!(
        state.side_target(tab3).model.as_deref(),
        Some("gemini/gemini-2.5-pro")
    );

    // Switching tabs and replaying the same session preserves tab 1's target and send command.
    state.right_pane.activate_tab_id(tab2);
    state.right_pane.activate_tab_id(tab1);
    state.apply_event(global_env(ServerEvent::SessionCreated {
        session_id: "s1".to_string(),
        title: "s1".to_string(),
    }));
    assert_eq!(
        state.side_target(tab1).model.as_deref(),
        Some(model_b.id.as_str())
    );
    let cmd = state
        .right_pane
        .side(tab1)
        .expect("tab1")
        .build_send_command("s1", "hello".to_string(), false);
    assert!(matches!(
        cmd,
        ClientCommand::SendSideChatMessage {
            target: Some(ref t),
            ..
        } if t.backend == BackendKind::Native
            && t.model.as_deref() == Some(model_b.id.as_str())
            && t.reasoning_effort.as_deref() == Some("high")
    ));

    // A handoff from the palette pins open tabs too, before the daemon reports the new backend.
    let _ = apply_palette_action(&mut state, PaletteAction::SwitchBackendHandoff, 24, 80);
    state.active_backend = BackendKind::Claude;
    state.model = None;
    assert_eq!(
        state.side_target(tab3).model.as_deref(),
        Some("gemini/gemini-2.5-pro")
    );

    // Picking the inherited model is a choice, so a later main change does not move it.
    state.active_backend = BackendKind::Native;
    state.model = Some(model_b.id.clone());
    let tab4 = state.right_pane.open_new_tab(RightPaneTab::SideChat);
    state.select_side_model(tab4, &model_b).expect("keep B");
    state.model = Some("gemini/gemini-2.5-pro".to_string());
    assert_eq!(
        state.side_target(tab4).model.as_deref(),
        Some(model_b.id.as_str())
    );

    // Selecting a CLI backend for a side chat is rejected and changes nothing.
    let claude_spec = zeal_gui::models::provider_default_spec(BackendKind::Claude, &catalog);
    let err = state
        .select_side_model(tab1, &claude_spec)
        .expect_err("CLI route must be rejected");
    assert!(err.contains("API models only"), "{err}");
    assert_eq!(
        state.side_target(tab1).model.as_deref(),
        Some(model_b.id.as_str())
    );

    // Switching to another session resets side chat targets.
    state.select_session("s2".to_string());
    assert!(state.right_pane.side(tab1).expect("tab1").target.is_none());
}

#[test]
fn a_refused_side_question_gives_the_draft_back() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.select_session("s1".to_string());
    let tab = state.right_pane.open_new_tab(RightPaneTab::SideChat);
    let thread_id = state.right_pane.side(tab).expect("tab").thread_id.clone();

    {
        let side = state.right_pane.side_mut(tab).expect("tab");
        side.draft = "why did this fail?".to_string();
        side.attach_files(vec![std::path::PathBuf::from("src/lib.rs")]);
        side.mark_sent();
    }
    assert!(state.right_pane.is_any_side_chat_busy());
    assert!(state.right_pane.side(tab).expect("tab").draft.is_empty());

    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "side chat cannot use Claude Code".to_string(),
    }));
    assert!(!state.right_pane.is_any_side_chat_busy());
    let side = state.right_pane.side(tab).expect("tab");
    assert_eq!(side.draft, "why did this fail?");
    assert_eq!(side.attachments.len(), 1);

    // A replay after a lost connection gives an unconfirmed question back too.
    state.right_pane.side_mut(tab).expect("tab").mark_sent();
    state.apply_event(global_env(ServerEvent::SessionCreated {
        session_id: "s1".to_string(),
        title: "s1".to_string(),
    }));
    assert!(!state.right_pane.is_any_side_chat_busy());
    let side = state.right_pane.side(tab).expect("tab");
    assert_eq!(side.draft, "why did this fail?");
    assert_eq!(side.attachments.len(), 1);

    // When the question event does arrive, the draft stays empty.
    state.right_pane.side_mut(tab).expect("tab").mark_sent();
    state.apply_event(env(
        "s1",
        5,
        ServerEvent::SideChatQuestion {
            content: "why did this fail?".to_string(),
            fresh: false,
            thread_id,
            quote: None,
            target: None,
        },
    ));
    let side = state.right_pane.side(tab).expect("tab");
    assert!(side.draft.is_empty());
    assert!(side.attachments.is_empty());
    assert!(!side.pending_send);
}

#[test]
fn branch_review_keeps_its_own_results() {
    use zeal_gui::right_pane::ChangesViewState;
    use zeal_protocol::{
        BranchComparison, ChangeAttribution, ChangeFileKind, CheckoutMode, DiffHunk, DiffLine,
        DiffLineKind, FileDiff, FileDiffStatus, RevisionPair, SessionChangeEntry,
        SessionChangesStatus, SessionCheckoutIdentity,
    };

    let mut state = session_state();
    state.right_pane.open_tab(RightPaneTab::Diffs);
    let tab_id = state.right_pane.active_diffs_tab_id().expect("diffs tab");

    // Populate working-tree summary and a managed worktree with an accepted hunk.
    let wt_cmd = state.request_changes(None);
    let ClientCommand::GetSessionChanges {
        generation: wt_gen, ..
    } = wt_cmd
    else {
        panic!("expected GetSessionChanges");
    };
    state.apply_event(global_env(ServerEvent::SessionChanges {
        session_id: "s1".to_string(),
        generation: wt_gen,
        checkout: SessionCheckoutIdentity {
            mode: CheckoutMode::Worktree,
            worktree_id: Some("wt-1".to_string()),
            path: Some("C:\\repo\\.zeal\\worktrees\\wt-1".to_string()),
            branch: Some("feat/x".to_string()),
            base_oid: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
            unborn: false,
            baseline_known: true,
        },
        status: SessionChangesStatus::Summary {
            files: vec![SessionChangeEntry {
                path: "dirty.rs".to_string(),
                old_path: None,
                kind: ChangeFileKind::Modified,
                untracked: false,
                index_only: false,
                added_lines: Some(3),
                removed_lines: Some(1),
                unavailable: None,
                attribution: ChangeAttribution::ChangedDuringSession,
            }],
            partial: false,
        },
    }));
    {
        let diffs = state.right_pane.diffs_mut(tab_id).expect("diffs");
        diffs.worktree_id = Some("wt-1".to_string());
        diffs.files = vec![FileDiff {
            path: "dirty.rs".to_string(),
            status: FileDiffStatus::Modified,
            hunks: vec![DiffHunk {
                id: "h1".to_string(),
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 2,
                lines: vec![DiffLine {
                    kind: DiffLineKind::Add,
                    content: "added".to_string(),
                }],
            }],
        }];
        diffs.accepted_hunks.insert("h1".to_string());
        assert!(diffs.build_apply_command().is_some());
    }
    let totals_before = state.right_pane.active_diffs().net_change_totals();
    assert_eq!(totals_before, Some((1, 3, 1)));
    let now = std::time::Instant::now();
    let activity_before = state.activity_rows_at(now);

    // Switch to Branch mode: build_apply_command must be None.
    state
        .right_pane
        .diffs_mut(tab_id)
        .expect("diffs")
        .branch
        .active = true;
    assert!(
        state
            .right_pane
            .diffs(tab_id)
            .expect("diffs")
            .build_apply_command()
            .is_none()
    );

    // Issue request 1, then change base and issue request 2; late reply 1 must be ignored.
    let ClientCommand::GetBranchChanges { generation: g1, .. } = state
        .request_branch_changes(tab_id, None)
        .expect("branch req 1")
    else {
        panic!("expected GetBranchChanges");
    };
    state
        .right_pane
        .diffs_mut(tab_id)
        .expect("diffs")
        .branch
        .select_base(Some("refs/heads/develop".to_string()));
    let ClientCommand::GetBranchChanges { generation: g2, .. } = state
        .request_branch_changes(tab_id, None)
        .expect("branch req 2")
    else {
        panic!("expected GetBranchChanges");
    };

    let revs_a = RevisionPair {
        merge_base_oid: "1111111111111111111111111111111111111111".to_string(),
        tip_oid: "2222222222222222222222222222222222222222".to_string(),
    };
    state.apply_event(global_env(ServerEvent::BranchChanges {
        session_id: "s1".to_string(),
        generation: g1,
        comparison: BranchComparison {
            branch: Some("refs/heads/feat/x".to_string()),
            base: Some("refs/heads/main".to_string()),
            revisions: Some(revs_a.clone()),
            default_base: Some("refs/heads/main".to_string()),
            branches: vec!["refs/heads/main".to_string()],
            branches_partial: false,
        },
        status: SessionChangesStatus::Summary {
            files: vec![SessionChangeEntry {
                path: "stale.rs".to_string(),
                old_path: None,
                kind: ChangeFileKind::Modified,
                untracked: false,
                index_only: false,
                added_lines: Some(99),
                removed_lines: Some(0),
                unavailable: None,
                attribution: ChangeAttribution::OriginUnknown,
            }],
            partial: false,
        },
    }));
    assert!(
        state
            .right_pane
            .diffs(tab_id)
            .expect("diffs")
            .branch
            .list
            .state
            .is_none(),
        "stale reply g1 must be ignored"
    );

    // Apply reply g2: branch summary must not change net_change_totals() or Activity rows.
    let cmp_a = BranchComparison {
        branch: Some("refs/heads/feat/x".to_string()),
        base: Some("refs/heads/develop".to_string()),
        revisions: Some(revs_a.clone()),
        default_base: Some("refs/heads/main".to_string()),
        branches: vec![
            "refs/heads/develop".to_string(),
            "refs/heads/feat/x".to_string(),
            "refs/heads/main".to_string(),
        ],
        branches_partial: false,
    };
    state.apply_event(global_env(ServerEvent::BranchChanges {
        session_id: "s1".to_string(),
        generation: g2,
        comparison: cmp_a.clone(),
        status: SessionChangesStatus::Summary {
            files: vec![SessionChangeEntry {
                path: "committed.rs".to_string(),
                old_path: None,
                kind: ChangeFileKind::Added,
                untracked: false,
                index_only: false,
                added_lines: Some(42),
                removed_lines: Some(5),
                unavailable: None,
                attribution: ChangeAttribution::OriginUnknown,
            }],
            partial: false,
        },
    }));
    assert_eq!(
        state.right_pane.active_diffs().net_change_totals(),
        totals_before
    );
    assert_eq!(state.activity_rows_at(now), activity_before);
    assert!(matches!(
        state
            .right_pane
            .diffs(tab_id)
            .expect("diffs")
            .branch
            .list
            .state,
        Some(ChangesViewState::Summary { .. })
    ));

    // Expand committed.rs; refresh with equal revisions keeps it open.
    state
        .right_pane
        .diffs_mut(tab_id)
        .expect("diffs")
        .branch
        .list
        .toggle_expand("committed.rs");
    let ClientCommand::GetBranchChanges { generation: g3, .. } = state
        .request_branch_changes(tab_id, None)
        .expect("branch req 3")
    else {
        panic!("expected GetBranchChanges");
    };
    state.apply_event(global_env(ServerEvent::BranchChanges {
        session_id: "s1".to_string(),
        generation: g3,
        comparison: cmp_a,
        status: SessionChangesStatus::Summary {
            files: vec![SessionChangeEntry {
                path: "committed.rs".to_string(),
                old_path: None,
                kind: ChangeFileKind::Added,
                untracked: false,
                index_only: false,
                added_lines: Some(42),
                removed_lines: Some(5),
                unavailable: None,
                attribution: ChangeAttribution::OriginUnknown,
            }],
            partial: false,
        },
    }));
    assert!(
        state
            .right_pane
            .diffs(tab_id)
            .expect("diffs")
            .branch
            .list
            .is_expanded("committed.rs")
    );

    // Refresh with new revisions closes the open file.
    let ClientCommand::GetBranchChanges { generation: g4, .. } = state
        .request_branch_changes(tab_id, None)
        .expect("branch req 4")
    else {
        panic!("expected GetBranchChanges");
    };
    state.apply_event(global_env(ServerEvent::BranchChanges {
        session_id: "s1".to_string(),
        generation: g4,
        comparison: BranchComparison {
            branch: Some("refs/heads/feat/x".to_string()),
            base: Some("refs/heads/develop".to_string()),
            revisions: Some(RevisionPair {
                merge_base_oid: "1111111111111111111111111111111111111111".to_string(),
                tip_oid: "3333333333333333333333333333333333333333".to_string(),
            }),
            default_base: Some("refs/heads/main".to_string()),
            branches: vec!["refs/heads/develop".to_string()],
            branches_partial: false,
        },
        status: SessionChangesStatus::Summary {
            files: vec![SessionChangeEntry {
                path: "committed.rs".to_string(),
                old_path: None,
                kind: ChangeFileKind::Added,
                untracked: false,
                index_only: false,
                added_lines: Some(45),
                removed_lines: Some(5),
                unavailable: None,
                attribution: ChangeAttribution::OriginUnknown,
            }],
            partial: false,
        },
    }));
    assert!(
        !state
            .right_pane
            .diffs(tab_id)
            .expect("diffs")
            .branch
            .list
            .is_expanded("committed.rs")
    );
    let cmp_b = state
        .right_pane
        .diffs(tab_id)
        .and_then(|diffs| diffs.branch.comparison.clone())
        .expect("comparison");

    // With the preference on, a new list opens its files and asks for one diff at a time.
    state.settings.parsed_config.files.expand_diffs = true;
    state
        .right_pane
        .diffs_mut(tab_id)
        .expect("diffs")
        .branch
        .select_base(None);
    let ClientCommand::GetBranchChanges { generation, .. } = state
        .request_branch_changes(tab_id, None)
        .expect("branch request")
    else {
        panic!("expected GetBranchChanges");
    };
    let entry = |path: &str| SessionChangeEntry {
        path: path.to_string(),
        old_path: None,
        kind: ChangeFileKind::Modified,
        untracked: false,
        index_only: false,
        added_lines: Some(1),
        removed_lines: Some(0),
        unavailable: None,
        attribution: ChangeAttribution::OriginUnknown,
    };
    state.apply_event(global_env(ServerEvent::BranchChanges {
        session_id: "s1".to_string(),
        generation,
        comparison: cmp_b,
        status: SessionChangesStatus::Summary {
            files: vec![entry("one.rs"), entry("two.rs")],
            partial: false,
        },
    }));
    assert!(matches!(
        state.take_branch_detail(),
        Some(ClientCommand::GetBranchChanges { file: Some(file), .. }) if file.path == "one.rs"
    ));
    assert!(
        state.take_branch_detail().is_none(),
        "one request at a time"
    );
}

#[test]
fn review_defaults_give_way_from_global_to_project_to_the_tab() {
    use zeal_protocol::{BranchComparison, SessionChangesStatus};

    let mut state = session_state();
    state.right_pane.open_tab(RightPaneTab::Diffs);
    let tab_id = state.right_pane.active_diffs_tab_id().expect("diffs tab");
    let sent_base = |command: Option<ClientCommand>| match command {
        Some(ClientCommand::GetBranchChanges { base, .. }) => base,
        other => panic!("expected GetBranchChanges, got {other:?}"),
    };
    let configure = |state: &mut GuiState, raw: &str| {
        state.settings.parsed_config = toml::from_str(raw).expect("valid");
    };

    assert!(state.request_branch_refresh().is_none(), "working tree");
    let global = "[review]\ncomparison = \"branch\"\nbase = \"refs/heads/develop\"\n";
    configure(&mut state, global);
    assert_eq!(
        sent_base(state.request_branch_refresh()).as_deref(),
        Some("refs/heads/develop")
    );

    let project =
        format!("{global}[review.projects]\n'E:\\repo' = {{ base = \"refs/heads/release\" }}\n");
    configure(&mut state, &project);
    let ClientCommand::GetBranchChanges {
        generation, base, ..
    } = state.request_branch_refresh().expect("request")
    else {
        panic!("expected GetBranchChanges");
    };
    assert_eq!(base.as_deref(), Some("refs/heads/release"));

    // A missing configured base is reported and not replaced.
    state.apply_event(global_env(ServerEvent::BranchChanges {
        session_id: "s1".to_string(),
        generation,
        comparison: BranchComparison::default(),
        status: SessionChangesStatus::Unavailable {
            reason: "Branch 'release' no longer exists. Choose another.".to_string(),
        },
    }));
    assert_eq!(
        state.default_base_note(tab_id),
        Some("This is the default base for this project.")
    );

    // The tab's own base and mode come first.
    let branch = &mut state.right_pane.diffs_mut(tab_id).expect("diffs").branch;
    branch.select_base(Some("refs/heads/main".to_string()));
    assert_eq!(
        sent_base(state.request_branch_refresh()).as_deref(),
        Some("refs/heads/main")
    );
    assert_eq!(
        state.project_base_candidate(tab_id).as_deref(),
        Some("refs/heads/main")
    );
    let branch = &mut state.right_pane.diffs_mut(tab_id).expect("diffs").branch;
    branch.choose_mode(false);
    assert!(state.request_branch_refresh().is_none());
}

#[test]
fn tool_chooser_lifecycle_preserves_draft_focus_and_populated_tabs() {
    use zeal_gui::actions::{InputFocus, KeyTarget, PendingConfirmation};
    use zeal_gui::palette::build_palette_items;
    use zeal_gui::right_pane::{RIGHT_PANE_TOOL_ORDER, ToolChooserAnchor};
    use zeal_gui::settings_model::SettingsSection;

    let mut state = session_state();
    state.left_pane_open = true;
    state.composer_text = "Keep this long draft intact while browsing tools.".to_string();
    state.input_focus = InputFocus::ThreadFilter;

    // Empty closed right pane opens the anchored chooser instead of shrinking chat.
    state.toggle_right_pane();
    assert!(!state.right_pane_open);
    assert!(state.right_pane.tool_chooser.open);
    assert_eq!(
        state.right_pane.tool_chooser.anchor,
        Some(ToolChooserAnchor::TitlebarButton)
    );
    assert_eq!(state.key_target(), KeyTarget::RightToolChooser);

    // Dismissing restores prior valid focus and keeps the active composer draft.
    assert!(state.dismiss_tool_chooser(true));
    assert!(!state.right_pane.tool_chooser.open);
    assert_eq!(state.input_focus, InputFocus::ThreadFilter);
    assert_eq!(
        state.composer_text,
        "Keep this long draft intact while browsing tools."
    );

    // Dismissing when prior focus became invalid falls back cleanly to Composer.
    state.toggle_right_pane();
    state.left_pane_open = false;
    assert!(state.dismiss_tool_chooser(true));
    assert_eq!(state.input_focus, InputFocus::Composer);

    // Selecting every tool from the chooser opens the right pane directly to it.
    for tool in RIGHT_PANE_TOOL_ORDER {
        state.right_pane_open = false;
        state.right_pane.tab_entries.clear();
        state.right_pane.open_tabs.clear();
        state.right_pane.active_tab_id = None;
        state.right_pane.launcher_open = true;
        state.open_tool_chooser(ToolChooserAnchor::TitlebarButton);
        state.select_tool_from_chooser(tool);
        assert!(state.right_pane_open);
        assert!(!state.right_pane.tool_chooser.open);
        assert_eq!(state.right_pane.visible_tab(), Some(tool));
        match tool {
            RightPaneTab::Terminal => assert_eq!(state.input_focus, InputFocus::Terminal),
            RightPaneTab::SideChat => assert_eq!(state.input_focus, InputFocus::SideChatInput),
            _ => assert_eq!(state.input_focus, InputFocus::Composer),
        }
    }

    // Focus isolation: palette, settings, and activity supersede/dismiss the chooser.
    state.right_pane_open = false;
    state.right_pane.tab_entries.clear();
    state.right_pane.open_tabs.clear();
    state.right_pane.active_tab_id = None;
    state.open_tool_chooser(ToolChooserAnchor::TitlebarButton);
    state.palette.open(build_palette_items(&[], &[]));
    assert_eq!(state.key_target(), KeyTarget::Palette);
    state.palette.close();
    assert_eq!(state.key_target(), KeyTarget::RightToolChooser);
    let _ = state.open_settings(SettingsSection::General);
    assert!(!state.right_pane.tool_chooser.open);
    state.settings.open = false;

    state.open_tool_chooser(ToolChooserAnchor::TitlebarButton);
    let _ = state.toggle_activity();
    assert!(!state.right_pane.tool_chooser.open);
    assert!(state.activity.is_expanded());
    assert_eq!(state.input_focus, InputFocus::ActivityPanel);
    state.close_activity();

    // Closing a running side chat (last tab) collapses the right pane cleanly.
    state.select_tool_from_chooser(RightPaneTab::SideChat);
    let side_id = state.right_pane.active_tab_id.expect("side tab");
    state.right_pane.side_mut(side_id).expect("side").draft = "side draft".to_string();
    state.request_confirmation(PendingConfirmation::CloseRunningSideChat {
        session_id: "s1".to_string(),
        tab_id: side_id,
        question_seq: 1,
    });
    let _ = state.confirm_pending_action();
    assert!(!state.right_pane_open);
    assert!(!state.right_pane.has_restorable_content());
    assert_eq!(state.input_focus, InputFocus::Composer);

    // Focus mode does not reopen an empty right pane.
    state.left_pane_open = false;
    state.right_pane_open = false;
    state.saved_panes_before_focus = Some((false, true));
    state.toggle_focus_mode();
    assert!(state.left_pane_open);
    assert!(!state.right_pane_open);

    // Preserves populated terminal/browser/side-chat state across collapse & reopen.
    state.select_tool_from_chooser(RightPaneTab::SideChat);
    state.right_pane.active_side_mut().draft = "saved side draft".to_string();
    state.toggle_right_pane();
    assert!(!state.right_pane_open);
    state.toggle_right_pane();
    assert!(state.right_pane_open);
    assert!(!state.right_pane.tool_chooser.open);
    assert_eq!(state.right_pane.active_side().draft, "saved side draft");
    assert_eq!(
        state.composer_text,
        "Keep this long draft intact while browsing tools."
    );
}

#[test]
fn review_files_expand_independently_and_refresh_open_diffs() {
    let entry = |path: &str| SessionChangeEntry {
        path: path.to_string(),
        old_path: None,
        kind: ChangeFileKind::Modified,
        untracked: false,
        index_only: false,
        added_lines: Some(1),
        removed_lines: Some(1),
        unavailable: None,
        attribution: ChangeAttribution::OriginUnknown,
    };
    let reply = |generation: u64, status: SessionChangesStatus| {
        global_env(ServerEvent::SessionChanges {
            session_id: "s1".to_string(),
            generation,
            checkout: SessionCheckoutIdentity {
                mode: CheckoutMode::Local,
                worktree_id: None,
                path: None,
                branch: Some("main".to_string()),
                base_oid: None,
                unborn: false,
                baseline_known: true,
            },
            status,
        })
    };
    let detail = |path: &str| SessionChangesStatus::Detail {
        file: sample_diff_files("h1", "h2")
            .into_iter()
            .map(|mut f| {
                f.path = path.to_string();
                f
            })
            .next()
            .expect("file"),
        old_path: None,
        index_only: false,
        attribution: ChangeAttribution::OriginUnknown,
    };
    let generation = |command: ClientCommand| match command {
        ClientCommand::GetSessionChanges { generation, .. } => generation,
        other => panic!("expected GetSessionChanges, got {other:?}"),
    };
    let summary = |paths: &[&str]| SessionChangesStatus::Summary {
        files: paths.iter().map(|p| entry(p)).collect(),
        partial: false,
    };

    let mut state = session_state();
    state.right_pane.open_tab(RightPaneTab::Diffs);
    let first = generation(state.request_changes(None));
    state.apply_event(reply(first, summary(&["a.rs", "b.rs"])));
    assert!(state.take_detail_refresh().is_none(), "rows start closed");

    // Two requests in flight at once: both answers arrive.
    let list = &mut state.right_pane.active_diffs_mut().changes;
    assert!(list.toggle_expand("a.rs"));
    let a = generation(state.request_changes(Some("a.rs".to_string())));
    assert!(
        state
            .right_pane
            .active_diffs_mut()
            .changes
            .toggle_expand("b.rs")
    );
    let b = generation(state.request_changes(Some("b.rs".to_string())));
    state.apply_event(reply(a, detail("a.rs")));
    state.apply_event(reply(b, detail("b.rs")));
    let list = &mut state.right_pane.active_diffs_mut().changes;
    assert!(list.detail("a.rs").is_some() && list.detail("b.rs").is_some());

    list.select_line("a.rs", 1, false);
    list.select_line("a.rs", 3, true);
    assert!(list.is_line_selected("a.rs", 2) && !list.is_line_selected("b.rs", 2));

    // Refreshes of the open diffs go out one by one.
    let both = generation(state.request_changes(None));
    state.apply_event(reply(both, summary(&["a.rs", "b.rs"])));
    let a = generation(state.take_detail_refresh().expect("a.rs"));
    state.apply_event(reply(a, detail("a.rs")));
    let b = generation(state.take_detail_refresh().expect("b.rs"));
    state.apply_event(reply(b, detail("b.rs")));
    assert!(state.take_detail_refresh().is_none());

    // A newer summary keeps open rows, shows the old diff and asks again.
    let next = generation(state.request_changes(None));
    state.apply_event(reply(next, summary(&["a.rs"])));
    let list = &state.right_pane.active_diffs().changes;
    assert!(list.detail("a.rs").is_some() && !list.is_expanded("b.rs"));
    assert!(!list.is_line_selected("b.rs", 2));
    assert!(state.take_detail_refresh().is_some());
    // A request in flight is not replaced, or frequent refreshes would never let it arrive.
    let again = generation(state.request_changes(None));
    state.apply_event(reply(again, summary(&["a.rs"])));
    assert!(state.take_detail_refresh().is_none());

    // A row that cannot be opened any more does not stay open over an old diff.
    let conflict = generation(state.request_changes(None));
    let mut conflicted = entry("a.rs");
    conflicted.kind = ChangeFileKind::Conflicted;
    state.apply_event(reply(
        conflict,
        SessionChangesStatus::Summary {
            files: vec![conflicted],
            partial: false,
        },
    ));
    assert!(!state.right_pane.active_diffs().changes.is_expanded("a.rs"));

    // Gutter numbers follow each side of the hunk.
    let hunk = &sample_diff_files("h1", "h2")[0].hunks[0];
    let numbers: Vec<_> = numbered_lines(hunk)
        .map(|(old, new, _)| (old, new))
        .collect();
    assert_eq!(numbers.first(), Some(&(Some(10), Some(10))));
    assert!(
        numbers
            .iter()
            .any(|(old, new)| old.is_none() && new.is_some())
    );
}

#[test]
fn branch_picker_filters_explains_and_refreshes_after_a_switch() {
    let mut state = session_state();
    assert!(matches!(
        state.open_branch_picker(),
        Some(ClientCommand::ListCheckoutBranches { session_id }) if session_id == "s1"
    ));
    assert_eq!(state.key_target(), KeyTarget::BranchPicker);
    let branch = |name: &str, worktree: Option<&str>| zeal_protocol::CheckoutBranch {
        name: name.to_string(),
        worktree_path: worktree.map(str::to_string),
    };
    let listed = zeal_protocol::CheckoutBranchList {
        current: Some("main".to_string()),
        branches: vec![
            branch("busy", Some("E:\\other")),
            branch("main", None),
            branch("topic", None),
        ],
        switch_blocked: Some("Uncommitted changes.".to_string()),
        ..Default::default()
    };
    let list_event = |list| {
        env(
            "s1",
            0,
            ServerEvent::CheckoutBranches {
                session_id: "s1".to_string(),
                list,
            },
        )
    };
    state.apply_event(list_event(listed.clone()));
    // The highlight starts on the current branch, which needs no switch.
    assert_eq!(state.branch_picker.as_ref().map(|p| p.selected), Some(1));

    state.set_branch_query("TOP");
    assert_eq!(state.activate_branch_row(0), None);
    let error = state.branch_picker.as_ref().and_then(|p| p.error.clone());
    assert_eq!(error.as_deref(), Some("Uncommitted changes."));

    // The pinned action follows the matches. It picks a base for a worktree instead.
    state.set_branch_query("");
    assert_eq!(state.activate_branch_row(3), None);
    assert!(matches!(
        state.activate_branch_row(2),
        Some(ClientCommand::CreateWorktree { base: Some(base), .. }) if base == "topic"
    ));
    assert!(state.worktree_pending);
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "no space".to_string(),
    }));
    assert_eq!(state.checkout_mode, CheckoutMode::Local);
    let error = state.branch_picker.as_ref().and_then(|p| p.error.clone());
    assert_eq!(error.as_deref(), Some("no space"));

    // Escape leaves the choice of a base first, then closes.
    state.escape_branch_picker();
    assert!(state.branch_picker.is_some());
    state.escape_branch_picker();
    assert!(state.open_branch_picker().is_some());
    state.apply_event(list_event(zeal_protocol::CheckoutBranchList {
        switch_blocked: None,
        ..listed
    }));
    state.set_branch_query("topic");
    assert!(matches!(
        state.activate_branch_row(0),
        Some(ClientCommand::SwitchCheckoutBranch { branch, .. }) if branch == "topic"
    ));
    state.apply_event(env(
        "s1",
        0,
        ServerEvent::CheckoutSwitched {
            session_id: "s1".to_string(),
            branch: "topic".to_string(),
        },
    ));
    assert!(state.branch_picker.is_none());
    assert!(
        state
            .take_git_commands()
            .iter()
            .any(|c| matches!(c, ClientCommand::GetSessionChanges { .. }))
    );
}

#[test]
fn branch_picker_reuses_cache_coalesces_reads_and_preserves_state_on_refresh() {
    let branch = |name: &str, worktree: Option<&str>| zeal_protocol::CheckoutBranch {
        name: name.to_string(),
        worktree_path: worktree.map(str::to_string),
    };
    let list_event = |sid: &str, list: zeal_protocol::CheckoutBranchList| {
        env(
            sid,
            0,
            ServerEvent::CheckoutBranches {
                session_id: sid.to_string(),
                list,
            },
        )
    };
    let initial = zeal_protocol::CheckoutBranchList {
        project: "repo-a".to_string(),
        current: Some("main".to_string()),
        branches: vec![branch("main", None), branch("topic/b", None)],
        ..Default::default()
    };

    let mut state = session_state();
    // Cold open + close + reopen coalesces into one in-flight read while keeping the shell open.
    assert!(matches!(
        state.open_branch_picker(),
        Some(ClientCommand::ListCheckoutBranches { session_id }) if session_id == "s1"
    ));
    assert!(
        state
            .branch_picker
            .as_ref()
            .is_some_and(|p| p.refreshing && p.list.is_none())
    );
    state.branch_picker = None;
    assert_eq!(state.open_branch_picker(), None);
    assert!(
        state
            .branch_picker
            .as_ref()
            .is_some_and(|p| p.refreshing && p.list.is_none())
    );

    // Reply populates both open picker and transient cache.
    state.apply_event(list_event("s1", initial.clone()));
    let picker = state.branch_picker.as_ref().expect("picker open");
    assert!(!picker.refreshing);
    assert_eq!(picker.list.as_ref(), Some(&initial));
    assert_eq!(picker.selected, 0);

    // Warm reopen paints cached rows immediately and coalesces close/reopen during refresh.
    state.branch_picker = None;
    assert!(matches!(
        state.open_branch_picker(),
        Some(ClientCommand::ListCheckoutBranches { session_id }) if session_id == "s1"
    ));
    let picker = state.branch_picker.as_ref().expect("warm picker open");
    assert!(picker.refreshing);
    assert_eq!(picker.list.as_ref(), Some(&initial));
    state.branch_picker = None;
    assert_eq!(state.open_branch_picker(), None);
    assert!(
        state
            .branch_picker
            .as_ref()
            .is_some_and(|p| p.refreshing && p.list.as_ref() == Some(&initial))
    );

    // Typing during refresh keeps query and selected branch name even when rows shift.
    state.set_branch_query("topic");
    let picker = state.branch_picker.as_mut().expect("picker open");
    assert_eq!(picker.selected, 0); // topic/b
    let shifted = zeal_protocol::CheckoutBranchList {
        branches: vec![
            branch("main", None),
            branch("topic/a", None),
            branch("topic/b", None),
        ],
        ..initial.clone()
    };
    state.apply_event(list_event("s1", shifted.clone()));
    let picker = state.branch_picker.as_ref().expect("picker open");
    assert!(!picker.refreshing);
    assert_eq!(picker.query, "topic");
    assert_eq!(picker.matches()[picker.selected].name, "topic/b");

    // Selecting the pinned action stays on the pinned action when new rows arrive.
    state.branch_picker = None;
    assert!(state.open_branch_picker().is_some());
    let pinned_idx = state.branch_picker.as_ref().expect("open").matches().len();
    state.branch_picker.as_mut().expect("open").selected = pinned_idx;
    let grown = zeal_protocol::CheckoutBranchList {
        branches: vec![
            branch("alpha", None),
            branch("main", None),
            branch("topic/a", None),
            branch("topic/b", None),
        ],
        ..initial.clone()
    };
    state.apply_event(list_event("s1", grown.clone()));
    let picker = state.branch_picker.as_ref().expect("open");
    assert_eq!(picker.selected, picker.matches().len());

    // External branch removal clamps selection to a valid branch instead of jumping to pinned action.
    state.branch_picker = None;
    assert!(state.open_branch_picker().is_some());
    state.branch_picker.as_mut().expect("open").selected = 3; // topic/b
    let removed = zeal_protocol::CheckoutBranchList {
        branches: vec![branch("alpha", None), branch("main", None)],
        ..initial.clone()
    };
    state.apply_event(list_event("s1", removed.clone()));
    let picker = state.branch_picker.as_ref().expect("open");
    assert_eq!(picker.selected, 1);
    assert_eq!(picker.matches()[picker.selected].name, "main");

    // Failed refresh keeps cached rows visible, clears refreshing, and allows retry.
    state.branch_picker = None;
    assert!(state.open_branch_picker().is_some());
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "refresh failed".to_string(),
    }));
    let picker = state.branch_picker.as_ref().expect("open");
    assert!(!picker.refreshing);
    assert_eq!(picker.list.as_ref(), Some(&removed));
    assert_eq!(picker.error.as_deref(), Some("refresh failed"));
    state.branch_picker = None;
    assert!(state.open_branch_picker().is_some());
    state.fail_branch_list_send("s1");
    assert!(
        state
            .branch_picker
            .as_ref()
            .is_some_and(|p| !p.refreshing && p.error.is_some())
    );
    state.branch_picker = None;
    assert!(state.open_branch_picker().is_some());

    // Refresh reporting a non-Git folder replaces stale rows and clears worktree base mode.
    state.branch_picker.as_mut().expect("open").new_worktree = true;
    let non_git = zeal_protocol::CheckoutBranchList {
        project: "repo-a".to_string(),
        unavailable: Some("This folder is not in a Git repository.".to_string()),
        ..Default::default()
    };
    state.apply_event(list_event("s1", non_git.clone()));
    let picker = state.branch_picker.as_ref().expect("open");
    assert!(!picker.new_worktree);
    assert_eq!(picker.list.as_ref(), Some(&non_git));
    assert_eq!(state.activate_branch_row(0), None);
}

#[test]
fn branch_picker_isolates_repos_invalidates_mutations_and_guards_stale_actions() {
    let branch = |name: &str| zeal_protocol::CheckoutBranch {
        name: name.to_string(),
        worktree_path: None,
    };
    let list_event = |sid: &str, list: zeal_protocol::CheckoutBranchList| {
        env(
            sid,
            0,
            ServerEvent::CheckoutBranches {
                session_id: sid.to_string(),
                list,
            },
        )
    };
    let make_session = |sid: &str, root: &str| zeal_protocol::SessionSummary {
        session_id: sid.to_string(),
        title: sid.to_string(),
        workspace_root: root.to_string(),
        active_backend: BackendKind::Echo,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        account: None,
        autonomy_mode: AutonomyMode::Supervised,
        pinned: false,
        archived: false,
        last_message_at: 0,
        created_at: 0,
        activity: zeal_protocol::SessionActivity::default(),
    };
    let repo_a = zeal_protocol::CheckoutBranchList {
        project: "repo-a".to_string(),
        current: Some("main-a".to_string()),
        branches: vec![branch("main-a"), branch("topic-a")],
        ..Default::default()
    };
    let repo_b = zeal_protocol::CheckoutBranchList {
        project: "repo-b".to_string(),
        current: Some("main-b".to_string()),
        branches: vec![branch("main-b"), branch("topic-b")],
        ..Default::default()
    };

    let mut state = session_state();
    state.apply_event(global_env(ServerEvent::SessionList {
        sessions: vec![
            make_session("s1", "E:\\repo-a"),
            make_session("s2", "E:\\repo-b"),
        ],
    }));
    state.select_session("s1".to_string());
    assert!(state.open_branch_picker().is_some());
    state.apply_event(list_event("s1", repo_a.clone()));
    let scope_s1 = state.branch_picker.as_ref().expect("picker").scope.clone();

    // Reopen s1 so a read is in flight, then switch to s2 (repo B).
    state.branch_picker = None;
    assert!(state.open_branch_picker().is_some());
    state.select_session("s2".to_string());
    assert!(state.open_branch_picker().is_some());
    let picker_s2 = state.branch_picker.as_ref().expect("s2 picker");
    assert!(picker_s2.list.is_none());

    // Late reply for s1 must not populate s2's picker or cache.
    state.apply_event(list_event("s1", repo_a.clone()));
    assert!(
        state
            .branch_picker
            .as_ref()
            .expect("s2 picker")
            .list
            .is_none()
    );
    state.apply_event(list_event("s2", repo_b.clone()));
    assert_eq!(
        state.branch_picker.as_ref().and_then(|p| p.list.as_ref()),
        Some(&repo_b)
    );

    // Clicking with a stale scope from s1 cannot act on s2.
    assert_eq!(
        state.activate_branch_target(
            &scope_s1,
            zeal_gui::branch_picker::BranchRowTarget::Branch("topic-a".to_string()),
        ),
        None
    );

    // Clicking a stale branch name that disappeared on refresh does nothing instead of switching another row.
    let scope_s2 = state.branch_picker.as_ref().expect("s2").scope.clone();
    assert_eq!(
        state.activate_branch_target(
            &scope_s2,
            zeal_gui::branch_picker::BranchRowTarget::Branch("removed-branch".to_string()),
        ),
        None
    );

    // Switching back to s1 shows cached repo-a rows immediately.
    state.select_session("s1".to_string());
    assert!(state.open_branch_picker().is_some());
    assert_eq!(
        state.branch_picker.as_ref().and_then(|p| p.list.as_ref()),
        Some(&repo_a)
    );

    // A mutation during an in-flight read invalidates cache, drops the stale reply, and queues a fresh read.
    state.apply_event(env("s1", 1, ServerEvent::TurnCompleted));
    state.apply_event(list_event(
        "s1",
        zeal_protocol::CheckoutBranchList {
            branches: vec![branch("stale-only")],
            ..repo_a.clone()
        },
    ));
    assert!(state.take_git_commands().iter().any(
        |c| matches!(c, ClientCommand::ListCheckoutBranches { session_id } if session_id == "s1")
    ));
    assert!(state.branch_picker.as_ref().is_some_and(|p| p.refreshing));
    let fresh_a = zeal_protocol::CheckoutBranchList {
        branches: vec![branch("main-a"), branch("fresh-a")],
        ..repo_a.clone()
    };
    state.apply_event(list_event("s1", fresh_a.clone()));
    assert_eq!(
        state.branch_picker.as_ref().and_then(|p| p.list.as_ref()),
        Some(&fresh_a)
    );

    // Refresh that blocks worktrees leaves new_worktree base mode.
    state.escape_branch_picker();
    assert!(state.open_branch_picker().is_some());
    state.branch_picker.as_mut().expect("open").new_worktree = true;
    state.apply_event(list_event(
        "s1",
        zeal_protocol::CheckoutBranchList {
            worktree_blocked: Some("Worktree blocked.".to_string()),
            ..fresh_a.clone()
        },
    ));
    assert!(!state.branch_picker.as_ref().expect("open").new_worktree);

    // Moving the active session to a new workspace closes the stale picker and clears its cache.
    state.apply_event(global_env(ServerEvent::SessionList {
        sessions: vec![
            make_session("s1", "E:\\repo-c"),
            make_session("s2", "E:\\repo-b"),
        ],
    }));
    assert!(state.branch_picker.is_none());
    assert!(state.open_branch_picker().is_some());
    assert!(
        state
            .branch_picker
            .as_ref()
            .expect("s1 moved")
            .list
            .is_none()
    );

    // Disconnecting clears cache and in-flight state.
    state.apply_event(list_event("s1", repo_a));
    state.disconnect("lost".to_string());
    state.connection_restored();
    assert!(state.open_branch_picker().is_some());
    assert!(
        state
            .branch_picker
            .as_ref()
            .expect("after disconnect")
            .list
            .is_none()
    );
}

#[test]
fn file_viewer_follows_display_preferences_without_changing_the_file() {
    let source = "\tfn a() {\n  \tmixed\nab\tc\n";
    let mut right = zeal_gui::right_pane::RightPaneState::default();
    let id = right.open_new_tab(RightPaneTab::Files);
    let files = right.files_mut(id).expect("files tab");
    files.apply_file_content("a.rs".to_string(), 1, 3, false, source.to_string());

    let mut prefs = FilesConfig::default();
    let texts = |files: &mut zeal_gui::right_pane::FileViewerState, prefs: &FilesConfig| {
        files
            .display_rows(6, prefs)
            .iter()
            .map(|row| row.text.clone())
            .collect::<Vec<_>>()
    };
    // Tabs advance to the next tab stop.
    assert_eq!(texts(files, &prefs), ["    fn a() {", "    mixed", "ab  c"]);
    prefs.tab_width = 2;
    assert_eq!(texts(files, &prefs), ["  fn a() {", "    mixed", "ab  c"]);

    // The preference wraps; the tab's own button overrides it until it changes.
    prefs.word_wrap = true;
    assert!(texts(files, &prefs).len() > 3);
    files.toggle_wrap(&prefs);
    assert_eq!(texts(files, &prefs).len(), 3);
    prefs.word_wrap = false;
    assert!(!files.wraps(&prefs));
    assert_eq!(files.content, source);
}

#[test]
fn review_opens_files_once_when_asked_to() {
    let entry = |path: &str, unavailable| SessionChangeEntry {
        path: path.to_string(),
        old_path: None,
        kind: ChangeFileKind::Modified,
        untracked: false,
        index_only: false,
        added_lines: Some(1),
        removed_lines: Some(1),
        unavailable,
        attribution: ChangeAttribution::OriginUnknown,
    };
    let mut files = vec![entry("0.bin", Some(ChangeUnavailableReason::Binary))];
    files.extend((10..25).map(|n| entry(&format!("{n}.rs"), None)));
    let reply = |generation: u64| {
        global_env(ServerEvent::SessionChanges {
            session_id: "s1".to_string(),
            generation,
            checkout: SessionCheckoutIdentity {
                mode: CheckoutMode::Local,
                worktree_id: None,
                path: None,
                branch: Some("main".to_string()),
                base_oid: None,
                unborn: false,
                baseline_known: true,
            },
            status: SessionChangesStatus::Summary {
                files: files.clone(),
                partial: false,
            },
        })
    };
    let mut state = session_state();
    state.settings.parsed_config.files.expand_diffs = true;
    state.right_pane.open_tab(RightPaneTab::Diffs);
    let ClientCommand::GetSessionChanges { generation, .. } = state.request_changes(None) else {
        panic!("summary request");
    };
    state.apply_event(reply(generation));

    let open = &state.right_pane.active_diffs().changes.expanded;
    assert_eq!(open.len(), MAX_AUTO_EXPANDED_FILES);
    assert!(!open.contains_key("0.bin"));
    assert!(state.take_detail_refresh().is_some(), "diffs are asked for");

    // A file the user closed stays closed when the list is read again.
    state
        .right_pane
        .active_diffs_mut()
        .changes
        .toggle_expand("10.rs");
    let ClientCommand::GetSessionChanges { generation, .. } = state.request_changes(None) else {
        panic!("summary request");
    };
    state.apply_event(reply(generation));
    assert!(!state.right_pane.active_diffs().changes.is_expanded("10.rs"));
}

#[test]
fn worktree_review_collapsible_rows_and_diff_line_copy_mention() {
    let mut state = session_state();
    state.right_pane.open_tab(RightPaneTab::Diffs);

    // Worktree files start collapsed by default and preserve per-hunk selection.
    let mut files = sample_diff_files("h1", "h2");
    files[0].path = "src/my file.rs".to_string();
    state
        .right_pane
        .active_diffs_mut()
        .expect_worktree(Some("wt-1".to_string()));
    state.apply_event(global_env(ServerEvent::DiffUpdated {
        worktree_id: "wt-1".to_string(),
        files: files.clone(),
    }));

    let diffs = state.right_pane.active_diffs();
    assert!(diffs.shows_worktree_diff());
    assert!(!diffs.is_worktree_expanded("src/my file.rs"));
    let (added, removed) = file_diff_line_counts(&files[0]);
    assert_eq!(diffs.worktree_totals(), Some((1, added, removed)));
    assert!(diffs.is_hunk_accepted("h1") && diffs.is_hunk_accepted("h2"));

    // Expanding, selecting lines (including reverse Shift+click), copying and @mentioning.
    let diffs = state.right_pane.active_diffs_mut();
    assert!(diffs.toggle_worktree_expand("src/my file.rs"));
    // Row 0 = context (new line 10), row 1 = remove (old 11, no new), row 2 = add (new 11).
    diffs.select_worktree_line("src/my file.rs", 2, false);
    diffs.select_worktree_line("src/my file.rs", 0, true);
    assert_eq!(
        diffs.selected_diff_text().as_deref(),
        selected_diff_lines_text(&files[0], 0, 2).as_deref()
    );
    assert_eq!(
        diffs.selected_diff_mention().as_deref(),
        Some("@\"src/my file.rs\":10-11")
    );

    // Side chat reads the main checkout, and no chat reads a branch that was picked to compare.
    assert_eq!(diffs.mention_targets(), (true, false));
    assert_eq!(DiffPanelState::default().mention_targets(), (true, true));
    let mut other_branch = DiffPanelState::default();
    other_branch.branch.choose_mode(true);
    other_branch
        .branch
        .select_branch(Some("refs/heads/other".to_string()));
    assert_eq!(other_branch.mention_targets(), (false, false));

    // Pure-deletion selection can still be copied, but produces no @mention.
    diffs.select_worktree_line("src/my file.rs", 1, false);
    assert!(diffs.selected_diff_text().is_some());
    assert_eq!(diffs.selected_diff_mention(), None);
    assert_eq!(selected_diff_lines_mention(&files[0], 1, 1), None);

    // Refresh with unchanged diff keeps expansion and selection; collapsing clears selection.
    diffs.select_worktree_line("src/my file.rs", 2, false);
    state.apply_event(global_env(ServerEvent::DiffUpdated {
        worktree_id: "wt-1".to_string(),
        files: files.clone(),
    }));
    assert!(
        state
            .right_pane
            .active_diffs()
            .is_worktree_expanded("src/my file.rs")
    );
    assert_eq!(
        state
            .right_pane
            .active_diffs()
            .selected_diff_mention()
            .as_deref(),
        Some("@\"src/my file.rs\":11")
    );

    // Toggling a hunk still controls ApplyWorktreeHunks payload.
    let diffs = state.right_pane.active_diffs_mut();
    diffs.toggle_hunk("h2");
    assert_eq!(
        diffs.build_apply_command(),
        Some(ClientCommand::ApplyWorktreeHunks {
            worktree_id: "wt-1".to_string(),
            selected_hunk_ids: vec!["h1".to_string()],
        })
    );

    // Collapsing clears selection; expand_diffs opens new files once and respects closed ones.
    assert!(!diffs.toggle_worktree_expand("src/my file.rs"));
    assert_eq!(diffs.selected_diff_text(), None);

    state.settings.parsed_config.files.expand_diffs = true;
    let mut second = files[0].clone();
    second.path = "src/new.rs".to_string();
    let mut two_files = files;
    two_files.push(second);
    state.apply_event(global_env(ServerEvent::DiffUpdated {
        worktree_id: "wt-1".to_string(),
        files: two_files,
    }));
    let diffs = state.right_pane.active_diffs();
    assert!(!diffs.is_worktree_expanded("src/my file.rs"));
    assert!(diffs.is_worktree_expanded("src/new.rs"));
}

#[test]
fn draft_reasoning_effort_survives_catalog_arrival_and_session_creation() {
    use zeal_gui::models::ReasoningLevel;
    use zeal_protocol::{
        AdvertisedModel, BackendAvailability, ModelCatalog, ProviderModels, SessionSummary,
    };

    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_backend = BackendKind::Codex;
    state.available_backends = vec![BackendAvailability {
        backend: BackendKind::Codex,
        acp_agent: None,
        available: true,
    }];

    // 1. Cold start before discovery: Codex (default) supports >= 2 stops from curated fallback,
    // and unset effort preserves provider default (None).
    assert!(state.active_model_spec().supported_reasoning.len() >= 2);
    assert_eq!(state.reasoning_effort, None);
    assert!(matches!(
        state.new_session_command("C:\\repo".to_string()),
        ClientCommand::CreateSession {
            reasoning_effort: None,
            ..
        }
    ));

    // 2. Late catalog arrival while picker is open (includes a non-reasoning model alongside
    // the capable default): slider stops must remain available without sending a message first.
    state.model_menu_open = true;
    state.apply_event(global_env(ServerEvent::ProviderModelsUpdated {
        providers: vec![ProviderModels {
            backend: BackendKind::Codex,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![
                    AdvertisedModel {
                        id: "gpt-5.4".to_string(),
                        display_name: "GPT-5.4".to_string(),
                        description: "Default".to_string(),
                        is_default: true,
                        reasoning_efforts: vec![
                            "low".to_string(),
                            "medium".to_string(),
                            "high".to_string(),
                            "xhigh".to_string(),
                        ],
                        default_reasoning_effort: Some("medium".to_string()),
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "gpt-plain".to_string(),
                        display_name: "GPT Plain".to_string(),
                        description: "No reasoning".to_string(),
                        is_default: false,
                        reasoning_efforts: Vec::new(),
                        default_reasoning_effort: None,
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                ],
            },
        }],
    }));
    assert_eq!(
        state.active_model_spec().supported_reasoning,
        vec![
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh,
        ]
    );
    assert_eq!(state.active_reasoning_level(), None);

    // 3. Selecting an effort before session creation is carried by new_session_command.
    state.reasoning_effort = Some("high".to_string());
    assert_eq!(state.active_reasoning_level(), Some(ReasoningLevel::High));
    assert!(matches!(
        state.new_session_command("C:\\repo".to_string()),
        ClientCommand::CreateSession {
            reasoning_effort: Some(ref effort),
            ..
        } if effort == "high"
    ));

    // 4. Draft selection made while CreateSession is in flight is synced to the created session
    // and not clobbered by a stale SessionList arriving before SessionUpdated.
    state.begin_new_session();
    state.snapshot_backend();
    state.reasoning_effort = Some("xhigh".to_string());
    state.mark_draft_backend_dirty();

    state.apply_event(global_env(ServerEvent::SessionCreated {
        session_id: "s-draft".to_string(),
        title: "New chat".to_string(),
    }));
    let pending = state.take_backend_commands();
    assert_eq!(
        pending,
        vec![ClientCommand::SetSessionBackend {
            session_id: "s-draft".to_string(),
            backend: BackendKind::Codex,
            model: None,
            acp_agent: None,
            reasoning_effort: Some("xhigh".to_string()),
        }]
    );

    // Stale SessionList from before SetSessionBackend took effect must not wipe out "xhigh".
    state.apply_event(global_env(ServerEvent::SessionList {
        sessions: vec![SessionSummary {
            session_id: "s-draft".to_string(),
            title: "New chat".to_string(),
            workspace_root: "C:\\repo".to_string(),
            active_backend: BackendKind::Codex,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            account: None,
            autonomy_mode: AutonomyMode::Supervised,
            pinned: false,
            archived: false,
            created_at: 0,
            last_message_at: 0,
            activity: zeal_protocol::SessionActivity::default(),
        }],
    }));
    assert_eq!(state.reasoning_effort.as_deref(), Some("xhigh"));

    // Authoritative SessionUpdated settles the backend state.
    state.apply_event(global_env(ServerEvent::SessionUpdated {
        session_id: "s-draft".to_string(),
        autonomy_mode: AutonomyMode::Supervised,
        active_backend: BackendKind::Codex,
        model: None,
        acp_agent: None,
        reasoning_effort: Some("xhigh".to_string()),
        account: None,
    }));
    assert_eq!(state.reasoning_effort.as_deref(), Some("xhigh"));
    assert!(state.backend_before_change.is_none());
}

#[test]
fn review_rows_virtualize_large_and_multiple_expanded_files_with_wrapping_and_explanations() {
    let entry =
        |path: &str, kind, unavailable: Option<ChangeUnavailableReason>| SessionChangeEntry {
            path: path.to_string(),
            old_path: None,
            kind,
            untracked: false,
            index_only: false,
            added_lines: unavailable.is_none().then_some(1200),
            removed_lines: unavailable.is_none().then_some(0),
            unavailable,
            attribution: ChangeAttribution::ChangedDuringSession,
        };

    let big_lines: Vec<DiffLine> = (0..1250)
        .map(|i| DiffLine {
            kind: DiffLineKind::Add,
            content: if i == 42 {
                format!("\tlet very_long_identifier = \"{}\";\n", "x".repeat(600))
            } else {
                format!("let line_{i} = {i};\n")
            },
        })
        .collect();
    let big_file = FileDiff {
        path: "src/large.rs".to_string(),
        status: FileDiffStatus::Modified,
        hunks: vec![DiffHunk {
            id: "h-big".to_string(),
            old_start: 1,
            old_lines: 0,
            new_start: 1,
            new_lines: big_lines.len(),
            lines: big_lines,
        }],
    };
    let second_file = FileDiff {
        path: "src/second.rs".to_string(),
        status: FileDiffStatus::Modified,
        hunks: vec![DiffHunk {
            id: "h-sec".to_string(),
            old_start: 5,
            old_lines: 1,
            new_start: 5,
            new_lines: 2,
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    content: "fn keep() {}\n".to_string(),
                },
                DiffLine {
                    kind: DiffLineKind::Add,
                    content: "\tprintln!(\"added\");\n".to_string(),
                },
            ],
        }],
    };

    let mut diffs = DiffPanelState::default();
    let checkout = SessionCheckoutIdentity {
        mode: CheckoutMode::Local,
        worktree_id: None,
        path: None,
        branch: Some("main".to_string()),
        base_oid: None,
        unborn: false,
        baseline_known: true,
    };
    let summary_files = vec![
        entry("src/large.rs", ChangeFileKind::Modified, None),
        entry("src/second.rs", ChangeFileKind::Modified, None),
        entry("src/protected.env", ChangeFileKind::Modified, None),
        entry("src/loading.rs", ChangeFileKind::Modified, None),
        entry(
            "assets/logo.png",
            ChangeFileKind::Modified,
            Some(ChangeUnavailableReason::Binary),
        ),
        entry(
            "data/huge.json",
            ChangeFileKind::Modified,
            Some(ChangeUnavailableReason::Oversized),
        ),
        entry(
            "src/conflict.rs",
            ChangeFileKind::Conflicted,
            Some(ChangeUnavailableReason::Conflicted),
        ),
    ];
    diffs.apply_session_changes(
        checkout.clone(),
        SessionChangesStatus::Summary {
            files: summary_files.clone(),
            partial: true,
        },
    );

    // Expand two large/normal files, one failed (protected) file, and one still-loading file.
    assert!(diffs.toggle_change_expand("src/large.rs"));
    assert!(diffs.toggle_change_expand("src/second.rs"));
    assert!(diffs.toggle_change_expand("src/protected.env"));
    assert!(diffs.toggle_change_expand("src/loading.rs"));
    diffs.apply_session_changes(
        checkout.clone(),
        SessionChangesStatus::Detail {
            file: big_file,
            old_path: None,
            index_only: false,
            attribution: ChangeAttribution::ChangedDuringSession,
        },
    );
    diffs.apply_session_changes(
        checkout.clone(),
        SessionChangesStatus::Detail {
            file: second_file,
            old_path: None,
            index_only: false,
            attribution: ChangeAttribution::ChangedDuringSession,
        },
    );
    diffs.changes.fail(
        "src/protected.env",
        "Protected path cannot be read.".to_string(),
    );

    let mut prefs = FilesConfig::default();
    let rows = diffs.review_rows(80, &prefs);

    // Partial banner, all 7 file rows, failure & loading notes, and ALL 1,250 + 2 diff lines
    // are present without a 1,000-line truncation cap.
    assert!(matches!(
        rows.rows.first(),
        Some(ReviewRow::Notice {
            tone: ReviewNoteTone::Warning,
            ..
        })
    ));
    let large_diff_lines: Vec<_> = rows
        .rows
        .iter()
        .filter(
            |r| matches!(r, ReviewRow::DiffLine { file_path, .. } if file_path == "src/large.rs"),
        )
        .collect();
    let second_diff_lines: Vec<_> = rows
        .rows
        .iter()
        .filter(
            |r| matches!(r, ReviewRow::DiffLine { file_path, .. } if file_path == "src/second.rs"),
        )
        .collect();
    assert_eq!(large_diff_lines.len(), 1250);
    assert_eq!(second_diff_lines.len(), 2);

    // The 600-char line is NOT truncated at 500 chars; widest_diff_cols covers it and measure_row
    // points to a cheap HunkHeader row instead of shaping the longest diff line.
    let widest_cols = rows
        .widest_diff_cols
        .expect("widest cols in horizontal scroll");
    assert!(widest_cols > 600);
    let measure_idx = rows.measure_row.expect("cheap measure row");
    assert!(matches!(
        rows.rows[measure_idx],
        ReviewRow::HunkHeader { .. }
    ));
    let line_42 = rows
        .rows
        .iter()
        .find(|r| matches!(r, ReviewRow::DiffLine { file_path, line_row: 42, .. } if file_path == "src/large.rs"))
        .expect("line 42 present");
    match line_42 {
        ReviewRow::DiffLine {
            part,
            gutter_digits,
            text,
            ..
        } => {
            assert_eq!(*part, 0);
            assert_eq!(*gutter_digits, 4);
            assert!(text.starts_with("    let very_long_identifier = \""));
            assert!(text.len() > 600);
        }
        other => panic!("expected DiffLine, got {other:?}"),
    }

    // Protected failure and loading explanations are preserved as FileNote rows.
    assert!(rows.rows.iter().any(|r| matches!(
        r,
        ReviewRow::FileNote { file_path, text, tone: ReviewNoteTone::Warning, .. }
            if file_path == "src/protected.env" && text.contains("Protected path")
    )));
    assert!(rows.rows.iter().any(|r| matches!(
        r,
        ReviewRow::FileNote { file_path, text, tone: ReviewNoteTone::Muted, .. }
            if file_path == "src/loading.rs" && text == "Loading diff…"
    )));
    // Binary, oversized, and conflicted entries remain ChangeFile rows with their unavailable tags.
    for path in ["assets/logo.png", "data/huge.json", "src/conflict.rs"] {
        assert!(rows.rows.iter().any(|r| matches!(
            r,
            ReviewRow::ChangeFile { entry, expanded: false, .. }
                if entry.path == path && entry.unavailable.is_some()
        )));
    }

    // Selecting lines does NOT invalidate the cached Arc<ReviewRows>.
    diffs.changes.select_line("src/large.rs", 42, false);
    let cached_again = diffs.review_rows(80, &prefs);
    assert!(std::sync::Arc::ptr_eq(&rows, &cached_again));

    // Enabling word wrap splits the long line into continuation rows sharing line_row 42,
    // and clears widest_diff_cols since FitList handles wrapped rows.
    prefs.word_wrap = true;
    prefs.tab_width = 2;
    let wrapped = diffs.review_rows(60, &prefs);
    assert!(!std::sync::Arc::ptr_eq(&rows, &wrapped));
    assert_eq!(wrapped.widest_diff_cols, None);
    let line_42_rows: Vec<_> = wrapped
        .rows
        .iter()
        .filter(|r| {
            matches!(
                r,
                ReviewRow::DiffLine { file_path, line_row: 42, .. } if file_path == "src/large.rs"
            )
        })
        .collect();
    assert!(line_42_rows.len() > 10);
    assert!(matches!(
        line_42_rows[0],
        ReviewRow::DiffLine {
            part: 0,
            new_line: Some(43),
            ..
        }
    ));
    assert!(matches!(
        line_42_rows[1],
        ReviewRow::DiffLine { part: 1, .. }
    ));

    // Collapse all collapses every file and keeps them closed on refresh even when expand_diffs is on.
    diffs.changes.open_new_files(true);
    diffs.changes.collapse_all();
    diffs.apply_session_changes(
        checkout,
        SessionChangesStatus::Summary {
            files: summary_files,
            partial: false,
        },
    );
    diffs.changes.open_new_files(true);
    assert!(diffs.changes.expanded.is_empty());
    let collapsed = diffs.review_rows(80, &FilesConfig::default());
    assert_eq!(collapsed.widest_diff_cols, None);
    assert_eq!(collapsed.rows.len(), 7);
}

#[test]
fn review_rows_worktree_hunks_findings_whole_lines_and_scroll_anchoring() {
    let mut diffs = DiffPanelState::default();
    diffs.expect_worktree(Some("wt-1".to_string()));
    let long_cr_line = format!("let s = \"{}\";\r\n", "a".repeat(700));
    assert!(whole_diff_text(&long_cr_line, 4).ends_with("<U+000D>"));

    let files = vec![
        FileDiff {
            path: "src/a.rs".to_string(),
            status: FileDiffStatus::Modified,
            hunks: vec![DiffHunk {
                id: "h-a".to_string(),
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 2,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        content: "fn a() {}\n".to_string(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Add,
                        content: long_cr_line,
                    },
                ],
            }],
        },
        FileDiff {
            path: "src/empty_added.rs".to_string(),
            status: FileDiffStatus::Added,
            hunks: vec![DiffHunk {
                id: "h-empty".to_string(),
                old_start: 0,
                old_lines: 0,
                new_start: 0,
                new_lines: 0,
                lines: Vec::new(),
            }],
        },
    ];
    diffs.apply_diff("wt-1".to_string(), files);
    diffs.apply_review(CrossReviewSummary {
        id: "rev-1".to_string(),
        session_id: "s1".to_string(),
        worktree_id: "wt-1".to_string(),
        author_backend: BackendKind::Claude,
        reviewer_backend: BackendKind::Native,
        status: "completed".to_string(),
        findings: vec![
            ReviewFinding {
                file: "src/other.rs".to_string(),
                line: Some(1),
                severity: ReviewSeverity::Info,
                comment: "Unknown file note".to_string(),
            },
            ReviewFinding {
                file: "src/a.rs".to_string(),
                line: None,
                severity: ReviewSeverity::Warning,
                comment: "File level note".to_string(),
            },
            ReviewFinding {
                file: "src/a.rs".to_string(),
                line: Some(2),
                severity: ReviewSeverity::Critical,
                comment: "Line 2 finding".to_string(),
            },
        ],
        created_at: 0,
    });

    assert!(diffs.toggle_worktree_expand("src/empty_added.rs"));
    let prefs = FilesConfig::default();
    let before = diffs.review_rows(80, &prefs);
    // Row layout before expanding src/a.rs:
    // 0: unknown-file Finding, 1: WorktreeFile src/a.rs, 2: WorktreeFile src/empty_added.rs, 3: HunkHeader h-empty
    let empty_file_idx = before
        .rows
        .iter()
        .position(
            |r| matches!(r, ReviewRow::WorktreeFile { path, .. } if path == "src/empty_added.rs"),
        )
        .expect("empty_added file row");
    assert!(before.rows.iter().any(|r| matches!(
        r,
        ReviewRow::HunkHeader { hunk_id, interactive: true, .. } if hunk_id == "h-empty"
    )));

    // Toggling a hunk or selecting lines does NOT invalidate the cached Arc<ReviewRows>.
    diffs.toggle_hunk("h-empty");
    let after_toggle = diffs.review_rows(80, &prefs);
    assert!(std::sync::Arc::ptr_eq(&before, &after_toggle));

    // Expanding src/a.rs ABOVE empty_added.rs shifts empty_added.rs down; scroll anchor tracks it!
    assert!(diffs.toggle_worktree_expand("src/a.rs"));
    let after_expand = diffs.review_rows(80, &prefs);
    assert!(after_expand.rows.iter().any(|r| matches!(
        r,
        ReviewRow::Finding { file_path: Some(p), in_code_block: true, .. } if p == "src/a.rs"
    )));
    assert!(after_expand.rows.iter().any(|r| matches!(
        r,
        ReviewRow::DiffLine { file_path, text, .. } if file_path == "src/a.rs" && text.ends_with("<U+000D>")
    )));

    let new_empty_idx = after_expand
        .rows
        .iter()
        .position(
            |r| matches!(r, ReviewRow::WorktreeFile { path, .. } if path == "src/empty_added.rs"),
        )
        .expect("empty_added shifted down");
    assert!(new_empty_idx > empty_file_idx);
    assert_eq!(
        anchored_review_scroll_index(&before.rows, &after_expand.rows, empty_file_idx),
        Some(new_empty_idx)
    );

    // Toggling word wrap anchors to the same diff line inside src/a.rs.
    let diff_line_idx = after_expand
        .rows
        .iter()
        .position(|r| matches!(r, ReviewRow::DiffLine { file_path, line_row: 1, .. } if file_path == "src/a.rs"))
        .expect("line 1");
    let mut wrap_prefs = prefs;
    wrap_prefs.word_wrap = true;
    let wrapped = diffs.review_rows(60, &wrap_prefs);
    let wrapped_line_idx =
        anchored_review_scroll_index(&after_expand.rows, &wrapped.rows, diff_line_idx)
            .expect("anchored across wrap toggle");
    assert!(matches!(
        &wrapped.rows[wrapped_line_idx],
        ReviewRow::DiffLine { file_path, line_row: 1, part: 0, .. } if file_path == "src/a.rs"
    ));

    // Collapsing src/a.rs while scrolled inside it falls back to src/a.rs's file header row.
    diffs.toggle_worktree_expand("src/a.rs");
    let collapsed = diffs.review_rows(80, &FilesConfig::default());
    let fallback_idx =
        anchored_review_scroll_index(&after_expand.rows, &collapsed.rows, diff_line_idx)
            .expect("fallback to file header");
    assert!(matches!(
        &collapsed.rows[fallback_idx],
        ReviewRow::WorktreeFile { path, .. } if path == "src/a.rs"
    ));
}

#[test]
fn review_rows_mixed_unicode_width_part_anchors_wrapped_notes_keyboard_focus_and_huge_lines() {
    // 1. Mixed ASCII (100 cols) and accented non-ASCII (60 chars -> 120 display cols):
    // widest_diff_cols must cover the maximum display columns so the 100-char ASCII line is never
    // clipped by measuring the narrower rendered accented line, and measure_row must stay on a cheap
    // HunkHeader instead of shaping the huge line.
    let mut diffs = DiffPanelState::default();
    let checkout = SessionCheckoutIdentity {
        mode: CheckoutMode::Local,
        worktree_id: None,
        path: None,
        branch: Some("main".to_string()),
        base_oid: None,
        unborn: false,
        baseline_known: true,
    };
    let entry = |path: &str, unavailable: Option<ChangeUnavailableReason>| SessionChangeEntry {
        path: path.to_string(),
        old_path: None,
        kind: ChangeFileKind::Modified,
        untracked: false,
        index_only: false,
        added_lines: unavailable.is_none().then_some(3),
        removed_lines: unavailable.is_none().then_some(0),
        unavailable,
        attribution: ChangeAttribution::ChangedDuringSession,
    };
    diffs.apply_session_changes(
        checkout.clone(),
        SessionChangesStatus::Summary {
            files: vec![
                entry("src/mixed.rs", None),
                entry("assets/bin.dat", Some(ChangeUnavailableReason::Binary)),
                entry("src/failed.rs", None),
                entry("src/tail.rs", None),
            ],
            partial: false,
        },
    );
    assert!(diffs.toggle_change_expand("src/mixed.rs"));
    assert!(diffs.toggle_change_expand("src/failed.rs"));
    let accented = "é".repeat(60); // 60 chars, 120 display cols (narrower in pixels than 100 ASCII)
    let ascii = "a".repeat(100); // 100 ASCII chars, 100 display cols
    diffs.apply_session_changes(
        checkout.clone(),
        SessionChangesStatus::Detail {
            file: FileDiff {
                path: "src/mixed.rs".to_string(),
                status: FileDiffStatus::Modified,
                hunks: vec![DiffHunk {
                    id: "h-mix".to_string(),
                    old_start: 1,
                    old_lines: 0,
                    new_start: 1,
                    new_lines: 2,
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Add,
                            content: format!("{accented}\n"),
                        },
                        DiffLine {
                            kind: DiffLineKind::Add,
                            content: format!("{ascii}\n"),
                        },
                    ],
                }],
            },
            old_path: None,
            index_only: false,
            attribution: ChangeAttribution::ChangedDuringSession,
        },
    );
    let long_reason = "Protected path outside allowed workspace scope: ".to_string()
        + &"nested/secret/segment/".repeat(6);
    diffs.changes.fail("src/failed.rs", long_reason.clone());

    let mut prefs = FilesConfig::default();
    let rows = diffs.review_rows(48, &prefs);
    // Gutter = 2 * (3 + 1) = 8, sign = 2, max text display cols = 120 -> 130 cols.
    assert_eq!(rows.widest_diff_cols, Some(130));
    let measure_idx = rows.measure_row.expect("cheap measure row");
    assert!(matches!(
        rows.rows[measure_idx],
        ReviewRow::HunkHeader { .. }
    ));

    // 5. Long file failure reasons wrap into multiple FileNote continuation rows (even when code wrap is off).
    let failure_rows: Vec<_> = rows
        .rows
        .iter()
        .filter_map(|r| match r {
            ReviewRow::FileNote {
                file_path,
                text,
                part,
                tone: ReviewNoteTone::Warning,
                ..
            } if file_path == "src/failed.rs" => Some((*part, text.as_str())),
            _ => None,
        })
        .collect();
    assert!(failure_rows.len() >= 3);
    assert_eq!(failure_rows[0].0, 0);
    assert_eq!(failure_rows[1].0, 1);
    let joined: String = failure_rows.iter().map(|(_, t)| *t).collect();
    assert_eq!(joined, long_reason);

    // 3. Wrapped continuation scroll anchor preserves exact part index and falls back to closest.
    prefs.word_wrap = true;
    let narrow_wrapped = diffs.review_rows(40, &prefs);
    let part_3_idx = narrow_wrapped
        .rows
        .iter()
        .position(|r| matches!(
            r,
            ReviewRow::DiffLine { file_path, line_row: 1, part: 3, .. } if file_path == "src/mixed.rs"
        ))
        .expect("wrapped part 3 of 100-char ascii line");
    // Refresh keeping same layout stays on exact part 3 (does not jump back to part 0).
    let refreshed = diffs.review_rows(40, &prefs);
    assert_eq!(
        anchored_review_scroll_index(&narrow_wrapped.rows, &refreshed.rows, part_3_idx),
        Some(part_3_idx)
    );
    // Widening viewport reduces parts to 2 (parts 0 and 1): falls back to closest part (1), not 0!
    let wider_wrapped = diffs.review_rows(72, &prefs);
    let closest_idx =
        anchored_review_scroll_index(&narrow_wrapped.rows, &wider_wrapped.rows, part_3_idx)
            .expect("fallback to closest part");
    assert!(matches!(
        &wider_wrapped.rows[closest_idx],
        ReviewRow::DiffLine { file_path, line_row: 1, part: 1, .. } if file_path == "src/mixed.rs"
    ));

    // 4. Huge line highlight guard skips highlighting above MAX_HIGHLIGHT_LINE_BYTES.
    assert!(should_highlight_diff_line("let x = 1;"));
    assert!(should_highlight_diff_line(
        &"a".repeat(MAX_HIGHLIGHT_LINE_BYTES)
    ));
    assert!(!should_highlight_diff_line(
        &"a".repeat(MAX_HIGHLIGHT_LINE_BYTES + 1)
    ));

    // 2. Keyboard focus stepping visits all expandable files (skipping Binary) and exits cleanly.
    let mut focus_diffs = DiffPanelState::default();
    focus_diffs.apply_session_changes(
        checkout,
        SessionChangesStatus::Summary {
            files: vec![
                entry("src/first.rs", None),
                entry("assets/bin.dat", Some(ChangeUnavailableReason::Binary)),
                entry("src/last.rs", None),
            ],
            partial: false,
        },
    );
    let focus_rows = focus_diffs.review_rows(80, &FilesConfig::default());
    // Tab enters first focusable row (index 0: src/first.rs).
    assert_eq!(
        focus_diffs.step_review_focus(&focus_rows.rows, true),
        Some(0)
    );
    // Next Tab skips Binary (index 1) and reaches src/last.rs (index 2).
    assert_eq!(
        focus_diffs.step_review_focus(&focus_rows.rows, true),
        Some(2)
    );
    // Next Tab past the last row clears focus and returns None to exit the list.
    assert_eq!(focus_diffs.step_review_focus(&focus_rows.rows, true), None);
    assert_eq!(focus_diffs.focused_row, None);
    // Shift+Tab entering from below lands on last focusable row (index 2).
    assert_eq!(
        focus_diffs.step_review_focus(&focus_rows.rows, false),
        Some(2)
    );
    // Up arrow moves to index 0; another Up arrow clamps at index 0.
    assert_eq!(
        focus_diffs.move_review_focus_arrow(&focus_rows.rows, false),
        Some(0)
    );
    assert_eq!(
        focus_diffs.move_review_focus_arrow(&focus_rows.rows, false),
        Some(0)
    );
    // Down arrow moves to index 2; another Down arrow clamps at index 2.
    assert_eq!(
        focus_diffs.move_review_focus_arrow(&focus_rows.rows, true),
        Some(2)
    );
    assert_eq!(
        focus_diffs.move_review_focus_arrow(&focus_rows.rows, true),
        Some(2)
    );

    // 5b. Long worktree findings also wrap into continuation rows, and keyboard focus visits
    // non-merged hunks while skipping merged ones.
    let mut wt_diffs = DiffPanelState::default();
    wt_diffs.expect_worktree(Some("wt-2".to_string()));
    wt_diffs.apply_diff("wt-2".to_string(), sample_diff_files("h1", "h2"));
    wt_diffs.record_merged(
        "wt-2",
        vec!["h1".to_string()],
        &["src/lib.rs".to_string()],
        1,
    );
    let long_comment = "This finding explains a subtle edge case in detail: ".to_string()
        + &"important-context ".repeat(8);
    wt_diffs.apply_review(CrossReviewSummary {
        id: "rev-long".to_string(),
        session_id: "s1".to_string(),
        worktree_id: "wt-2".to_string(),
        author_backend: BackendKind::Claude,
        reviewer_backend: BackendKind::Codex,
        status: "completed".to_string(),
        findings: vec![ReviewFinding {
            file: "src/lib.rs".to_string(),
            line: Some(12),
            severity: ReviewSeverity::Critical,
            comment: long_comment.clone(),
        }],
        created_at: 0,
    });
    assert!(wt_diffs.toggle_worktree_expand("src/lib.rs"));
    let wt_rows = wt_diffs.review_rows(48, &FilesConfig::default());
    let finding_parts: Vec<_> = wt_rows
        .rows
        .iter()
        .filter_map(|r| match r {
            ReviewRow::Finding {
                file_path: Some(p),
                text,
                part,
                in_code_block: true,
                ..
            } if p == "src/lib.rs" => Some((*part, text.as_str())),
            _ => None,
        })
        .collect();
    assert!(finding_parts.len() >= 3);
    assert_eq!(finding_parts[0].0, 0);
    let joined_finding: String = finding_parts.iter().map(|(_, t)| *t).collect();
    assert!(joined_finding.contains(&long_comment));

    // Keyboard focus: row 0 is WorktreeFile src/lib.rs; next skips merged h1 and lands on h2!
    let file_row = wt_diffs
        .step_review_focus(&wt_rows.rows, true)
        .expect("file");
    assert!(matches!(
        wt_rows.rows[file_row],
        ReviewRow::WorktreeFile { .. }
    ));
    let hunk_row = wt_diffs.step_review_focus(&wt_rows.rows, true).expect("h2");
    assert!(matches!(
        &wt_rows.rows[hunk_row],
        ReviewRow::HunkHeader { hunk_id, .. } if hunk_id == "h2"
    ));
    assert_eq!(wt_diffs.step_review_focus(&wt_rows.rows, true), None);
}
