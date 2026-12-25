use zeal_gui::state::{ChatBlock, GuiState, ToolRowKind};
use zeal_gui::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use zeal_protocol::{EventEnvelope, PermissionDecision, ServerEvent, WorkspaceTrustState};

fn env(session_id: &str, seq: u64, event: ServerEvent) -> EventEnvelope {
    EventEnvelope {
        session_id: session_id.to_string(),
        seq,
        event,
    }
}

#[test]
fn launchpad_transitions_to_chat_and_replays_in_lockstep() {
    let stream = vec![
        env(
            "s1",
            1,
            ServerEvent::SessionCreated {
                session_id: "s1".to_string(),
                title: "Refactor composer".to_string(),
            },
        ),
        env(
            "s1",
            2,
            ServerEvent::UserMessage {
                content: "inspect the composer and run tests".to_string(),
            },
        ),
        env(
            "s1",
            3,
            ServerEvent::ThinkingDelta {
                text: "Checking files first...".to_string(),
            },
        ),
        env(
            "s1",
            4,
            ServerEvent::ToolCallStarted {
                call_id: "c1".to_string(),
                tool_name: "read_file".to_string(),
                input_summary: "src/composer.rs".to_string(),
            },
        ),
        env(
            "s1",
            5,
            ServerEvent::ToolCallOutput {
                call_id: "c1".to_string(),
                chunk: "fn render() {}".to_string(),
                is_error: false,
            },
        ),
        env(
            "s1",
            6,
            ServerEvent::ToolCallCompleted {
                call_id: "c1".to_string(),
                is_error: false,
                summary: "ok".to_string(),
            },
        ),
        env(
            "s1",
            7,
            ServerEvent::ToolCallStarted {
                call_id: "c2".to_string(),
                tool_name: "read_file".to_string(),
                input_summary: "src/chat.rs".to_string(),
            },
        ),
        env(
            "s1",
            8,
            ServerEvent::ToolCallCompleted {
                call_id: "c2".to_string(),
                is_error: false,
                summary: "ok".to_string(),
            },
        ),
        env(
            "s1",
            9,
            ServerEvent::ToolCallStarted {
                call_id: "c3".to_string(),
                tool_name: "Bash".to_string(),
                input_summary: "cargo test".to_string(),
            },
        ),
        env(
            "s1",
            10,
            ServerEvent::ToolCallCompleted {
                call_id: "c3".to_string(),
                is_error: false,
                summary: "pass".to_string(),
            },
        ),
        env(
            "s1",
            11,
            ServerEvent::TokenDelta {
                text: "Everything looks good!".to_string(),
            },
        ),
        env("s1", 12, ServerEvent::TurnCompleted),
    ];

    let mut live = GuiState::new("C:\\repo".to_string());
    assert!(live.is_launchpad());

    // Feed through tool completions and verify tool group is expanded while tools run.
    for e in &stream[..10] {
        live.apply_event(e.clone());
    }
    assert!(!live.is_launchpad());
    let tool_idx = live
        .blocks
        .iter()
        .position(|b| matches!(b, ChatBlock::ToolGroup(_)))
        .expect("tool group exists");
    if let ChatBlock::ToolGroup(group) = &live.blocks[tool_idx] {
        assert!(
            group.expanded,
            "tool group must stay expanded during tool activity"
        );
        assert_eq!(group.items.len(), 3);
        assert_eq!(group.items[0].kind, ToolRowKind::Read);
        assert_eq!(group.items[2].kind, ToolRowKind::Run);
        assert_eq!(group.summary_label(), "Ran 1 command · read 2 files");
    }

    // Once assistant TokenDelta resumes, tool group auto-folds.
    live.apply_event(stream[10].clone());
    live.apply_event(stream[11].clone());
    if let ChatBlock::ToolGroup(group) = &live.blocks[tool_idx] {
        assert!(
            !group.expanded,
            "tool group must auto-fold once assistant text streams"
        );
    }

    // Manual toggle re-expands.
    live.toggle_tool_group(tool_idx);
    if let ChatBlock::ToolGroup(group) = &live.blocks[tool_idx] {
        assert!(group.expanded);
    }
    live.toggle_tool_group(tool_idx);

    // Late-attaching client replaying from seq 0 must match live identically.
    let mut replayed = GuiState::new("C:\\repo".to_string());
    replayed.select_session("s1".to_string());
    for e in &stream {
        replayed.apply_event(e.clone());
    }
    replayed.apply_event(env(
        "s1",
        12,
        ServerEvent::ReplayComplete {
            session_id: "s1".to_string(),
            last_seq: 12,
        },
    ));
    assert_eq!(live.blocks, replayed.blocks);
    assert_eq!(live.active_session_id, replayed.active_session_id);
    assert_eq!(live.streaming, replayed.streaming);
}

#[test]
fn thread_history_back_and_forward_navigation_and_pane_toggles() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s1".to_string());
    state.select_session("s2".to_string());
    state.select_session("s3".to_string());
    assert_eq!(state.active_session_id.as_deref(), Some("s3"));

    assert_eq!(state.navigate_back().as_deref(), Some("s2"));
    assert_eq!(state.active_session_id.as_deref(), Some("s2"));
    assert_eq!(state.navigate_back().as_deref(), Some("s1"));
    assert_eq!(state.navigate_back(), None);

    assert_eq!(state.navigate_forward().as_deref(), Some("s2"));
    assert_eq!(state.navigate_forward().as_deref(), Some("s3"));
    assert_eq!(state.navigate_forward(), None);

    // Pane toggles.
    let left_before = state.left_pane_open;
    let right_before = state.right_pane_open;
    state.toggle_left_pane();
    state.toggle_right_pane();
    assert_eq!(state.left_pane_open, !left_before);
    assert_eq!(state.right_pane_open, !right_before);
}

#[test]
fn composer_mention_detection_and_insertion() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.composer_text = "check @comp".to_string();
    assert_eq!(state.active_mention_prefix(), Some("comp"));

    assert!(state.accept_mention("@src/composer.rs"));
    assert_eq!(state.composer_text, "check @src/composer.rs ");
    assert_eq!(state.active_mention_prefix(), None);

    // Multi-byte UTF-8 before @ works safely without slicing panic.
    state.composer_text = "確認 🦀 @ren".to_string();
    assert_eq!(state.active_mention_prefix(), Some("ren"));
    assert!(state.accept_mention("@symbol:render_composer"));
    assert_eq!(state.composer_text, "確認 🦀 @symbol:render_composer ");

    // Email addresses must NOT trigger mention autocomplete.
    state.composer_text = "email user@example.com".to_string();
    assert_eq!(state.active_mention_prefix(), None);
}

#[test]
fn permission_card_and_trust_banner_lifecycle() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s1".to_string());

    state.apply_event(env(
        "s1",
        1,
        ServerEvent::WorkspaceTrustStatus {
            workspace_root: "C:\\repo".to_string(),
            state: WorkspaceTrustState::Untrusted,
            bundle_sha256: Some("abc123".to_string()),
            files: Vec::new(),
            notices: vec!["hooks.toml found".to_string()],
        },
    ));
    assert!(
        state
            .trust_banner
            .as_ref()
            .is_some_and(|b| b.is_restricted())
    );

    state.apply_event(env(
        "s1",
        2,
        ServerEvent::WorkspaceTrustStatus {
            workspace_root: "C:\\repo".to_string(),
            state: WorkspaceTrustState::Trusted,
            bundle_sha256: Some("abc123".to_string()),
            files: Vec::new(),
            notices: Vec::new(),
        },
    ));
    assert!(
        state
            .trust_banner
            .as_ref()
            .is_some_and(|b| !b.is_restricted())
    );

    state.apply_event(env(
        "s1",
        3,
        ServerEvent::PermissionRequested {
            request_id: "req-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run cargo test".to_string(),
            detail: "{\"command\":\"cargo test\"}".to_string(),
        },
    ));
    assert_eq!(
        state
            .pending_approvals
            .front()
            .map(|p| p.request_id.as_str()),
        Some("req-1")
    );

    state.apply_event(env(
        "s1",
        4,
        ServerEvent::PermissionResolved {
            request_id: "req-1".to_string(),
            decision: PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        },
    ));
    assert!(state.pending_approvals.is_empty());
}

#[test]
fn theme_tokens_differ_across_light_dark_and_solid_frosted() {
    let light_solid = ThemeTokens::for_mode(ThemeMode::Light, SurfaceStyle::Solid);
    let dark_solid = ThemeTokens::for_mode(ThemeMode::Dark, SurfaceStyle::Solid);
    let light_frosted = ThemeTokens::for_mode(ThemeMode::Light, SurfaceStyle::Frosted);
    let dark_frosted = ThemeTokens::for_mode(ThemeMode::Dark, SurfaceStyle::Frosted);

    assert_ne!(light_solid.bg_canvas, dark_solid.bg_canvas);
    assert_ne!(light_solid.text_primary, dark_solid.text_primary);
    assert_ne!(light_solid.bg_canvas, light_frosted.bg_canvas);
    assert_ne!(dark_solid.bg_canvas, dark_frosted.bg_canvas);
}

#[test]
fn review_fixes_autofold_once_concurrent_approvals_stale_search_and_tool_kinds() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s1".to_string());

    // Minor 1: MCP and non-read names must not be misclassified as Read.
    assert_eq!(
        ToolRowKind::from_tool_name("mcp__github__read_issue"),
        ToolRowKind::Plugin
    );
    assert_eq!(
        ToolRowKind::from_tool_name("cross_review"),
        ToolRowKind::Other
    );
    assert_eq!(
        ToolRowKind::from_tool_name("thread_status"),
        ToolRowKind::Other
    );
    assert_eq!(ToolRowKind::from_tool_name("read_file"), ToolRowKind::Read);

    // I7: Manual expand during streaming must NOT be slammed shut by the next TokenDelta.
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::ToolCallStarted {
            call_id: "c1".to_string(),
            tool_name: "read_file".to_string(),
            input_summary: "a.rs".to_string(),
        },
    ));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::ToolCallCompleted {
            call_id: "c1".to_string(),
            is_error: false,
            summary: "ok".to_string(),
        },
    ));
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::TokenDelta {
            text: "First chunk ".to_string(),
        },
    ));
    if let ChatBlock::ToolGroup(g) = &state.blocks[0] {
        assert!(!g.expanded, "should auto-fold on first TokenDelta");
    } else {
        panic!("expected ToolGroup");
    }
    state.toggle_tool_group(0); // user manually expands while streaming
    state.apply_event(env(
        "s1",
        4,
        ServerEvent::TokenDelta {
            text: "Second chunk".to_string(),
        },
    ));
    if let ChatBlock::ToolGroup(g) = &state.blocks[0] {
        assert!(
            g.expanded,
            "manual expand must survive subsequent TokenDeltas"
        );
    }

    // I5: Concurrent PermissionRequested events must queue rather than overwrite.
    state.apply_event(env(
        "s1",
        5,
        ServerEvent::PermissionRequested {
            request_id: "r1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "cmd 1".to_string(),
            detail: String::new(),
        },
    ));
    state.apply_event(env(
        "s1",
        6,
        ServerEvent::PermissionRequested {
            request_id: "r2".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "cmd 2".to_string(),
            detail: String::new(),
        },
    ));
    assert_eq!(state.pending_approvals.len(), 2);
    assert_eq!(
        state
            .pending_approvals
            .front()
            .map(|p| p.request_id.as_str()),
        Some("r1")
    );
    state.apply_event(env(
        "s1",
        7,
        ServerEvent::PermissionResolved {
            request_id: "r1".to_string(),
            decision: PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        },
    ));
    assert_eq!(state.pending_approvals.len(), 1);
    assert_eq!(
        state
            .pending_approvals
            .front()
            .map(|p| p.request_id.as_str()),
        Some("r2")
    );

    // I9: Stale SessionSearchResults must not overwrite results for a newer query.
    state.search_query = "newest".to_string();
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionSearchResults {
            query: "newest".to_string(),
            matches: vec![zeal_protocol::SessionSearchMatch {
                session_id: "s-new".to_string(),
                title: "Newest".to_string(),
                workspace_root: "C:\\repo".to_string(),
                snippet: String::new(),
                created_at: 2,
            }],
        },
    ));
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionSearchResults {
            query: "stale".to_string(),
            matches: vec![],
        },
    ));
    assert_eq!(state.search_results.len(), 1);
    assert_eq!(state.search_results[0].session_id, "s-new");

    // I8: Late SessionCreated from an earlier request must not hijack active session.
    state.apply_event(env(
        "s-hijack",
        1,
        ServerEvent::SessionCreated {
            session_id: "s-hijack".to_string(),
            title: "Stale".to_string(),
        },
    ));
    assert_eq!(state.active_session_id.as_deref(), Some("s1"));
    assert!(!state.blocks.is_empty());

    // I8: WorkspaceTrustStatus and WorkspaceInfo for another workspace must be ignored.
    state.apply_event(env(
        "",
        0,
        ServerEvent::WorkspaceInfo {
            workspace_root: "C:\\other-repo".to_string(),
            hostname: "other-host".to_string(),
            git_branch: Some("other".to_string()),
            is_git_repo: true,
        },
    ));
    assert!(state.workspace_info.is_none());

    // I3: Active worktree tracking from WorktreeStatusChanged.
    state.apply_event(env(
        "s1",
        8,
        ServerEvent::WorktreeStatusChanged {
            worktree: zeal_protocol::WorktreeSummary {
                id: "wt-1".to_string(),
                session_id: "s1".to_string(),
                path: "C:\\repo\\.zeal\\worktrees\\wt-1".to_string(),
                branch: "zeal/s1/wt-1".to_string(),
                base_oid: "abc".to_string(),
                changed_files: 0,
                status: zeal_protocol::WorktreeStatus::Active,
                created_at: 1,
            },
        },
    ));
    assert_eq!(state.active_worktree_id.as_deref(), Some("wt-1"));
}
