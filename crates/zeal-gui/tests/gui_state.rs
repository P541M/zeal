use zeal_gui::settings_model::SettingsSection;
use zeal_gui::state::{ChatBlock, GuiState, ToolRowKind};
use zeal_gui::theme::{SurfaceStyle, ThemeMode, ThemeTokens, contrast_ratio};
use zeal_protocol::{
    ClientCommand, EventEnvelope, PermissionDecision, ServerEvent, WorkspaceTrustState,
};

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

const THEMES: [(ThemeMode, SurfaceStyle); 4] = [
    (ThemeMode::Light, SurfaceStyle::Solid),
    (ThemeMode::Light, SurfaceStyle::Frosted),
    (ThemeMode::Dark, SurfaceStyle::Solid),
    (ThemeMode::Dark, SurfaceStyle::Frosted),
];

/// Stands for what is behind a frosted window.
const BACKDROP: u32 = 0x808080FF;

fn backgrounds(tokens: &ThemeTokens) -> [u32; 3] {
    [
        tokens.bg_canvas,
        tokens.bg_surface,
        tokens.bg_surface_elevated,
    ]
}

fn assert_readable(name: &str, color: u32, tokens: &ThemeTokens, theme: (ThemeMode, SurfaceStyle)) {
    for background in backgrounds(tokens) {
        let ratio = contrast_ratio(color, background, BACKDROP);
        assert!(
            ratio >= 4.5,
            "{name} {color:08X} on {background:08X} in {theme:?}: {ratio:.2}"
        );
    }
}

#[test]
fn contrast_ratio_matches_known_values() {
    let black_on_white = contrast_ratio(0x000000FF, 0xFFFFFFFF, BACKDROP);
    assert!((black_on_white - 21.0).abs() < 0.001, "{black_on_white}");
    let grey_on_white = contrast_ratio(0x777777FF, 0xFFFFFFFF, BACKDROP);
    assert!((grey_on_white - 4.48).abs() <= 0.01, "{grey_on_white}");
    // A colour that lets all through is the backdrop.
    let through = contrast_ratio(0x00000000, 0x00000000, 0xFFFFFFFF);
    assert!((through - 1.0).abs() < 0.001, "{through}");
}

#[test]
fn text_is_readable_in_every_theme() {
    for theme in THEMES {
        let t = ThemeTokens::for_mode(theme.0, theme.1);
        for (name, color) in [
            ("text_primary", t.text_primary),
            ("text_secondary", t.text_secondary),
            ("text_muted", t.text_muted),
            ("success", t.success),
            ("warning", t.warning),
            ("danger", t.danger),
            ("accent_text", t.accent_text),
        ] {
            assert_readable(name, color, &t, theme);
        }
    }
}

#[test]
fn accent_text_works_for_user_accents() {
    for theme in THEMES {
        for accent in ["#FFFF00", "#000000", "#FFFFFF", "#0000FF", "#808080"] {
            let t = ThemeTokens::for_mode(theme.0, theme.1).with_accent(accent, theme.0, theme.1);
            assert_readable("accent_text", t.accent_text, &t, theme);
        }
        // An accent that is readable already is used as it is.
        let readable = match theme.0 {
            ThemeMode::Light => "#000080",
            ThemeMode::Dark => "#FFFF80",
        };
        let t = ThemeTokens::for_mode(theme.0, theme.1).with_accent(readable, theme.0, theme.1);
        assert_eq!(t.accent_text, t.accent);
    }
}

#[test]
fn the_other_colours_are_unchanged() {
    let [light, frosted, dark, dark_frosted] =
        THEMES.map(|(mode, surface)| ThemeTokens::for_mode(mode, surface));
    assert_eq!(
        [light.danger, light.accent, frosted.accent],
        [0xC0392BFF, 0xE8894FFF, 0xE28247FF]
    );
    assert_eq!(
        [light.text_muted, light.success, light.warning],
        [0x666C74FF, 0x1D7B4CFF, 0x9E5C0CFF]
    );
    assert_eq!(
        [
            frosted.text_muted,
            frosted.success,
            frosted.warning,
            frosted.danger
        ],
        [0x5A5F68FF, 0x196D42FF, 0x8B500AFF, 0xB03124FF]
    );
    assert_eq!(
        [dark.text_muted, dark.success, dark.warning, dark.danger],
        [0x838389FF, 0x52C480FF, 0xE0A243FF, 0xE86A60FF]
    );
    assert_eq!(
        [
            dark_frosted.text_muted,
            dark_frosted.success,
            dark_frosted.warning,
            dark_frosted.danger
        ],
        [0x919199FF, 0x5CD08AFF, 0xEBB053FF, 0xF0776EFF]
    );
}

fn update_status(latest: Option<&str>, message: &str) -> EventEnvelope {
    env(
        "",
        0,
        ServerEvent::UpdateStatus {
            current_version: "0.1.0".to_string(),
            latest_version: latest.map(str::to_string),
            message: message.to_string(),
        },
    )
}

const AVAILABLE: &str = "Zeal 9.9.9 is available. Run `zeal update`.";

#[test]
fn an_update_is_shown_once_and_never_installed() {
    let mut state = GuiState::new("ws".to_string());
    state.apply_event(update_status(None, "Zeal 0.1.0 is up to date."));
    assert_eq!(state.update, None, "nobody asked");

    state.apply_event(update_status(Some("9.9.9"), AVAILABLE));
    let notice = state.update.clone().expect("notice");
    assert_eq!(notice.latest.as_deref(), Some("9.9.9"));
    assert_eq!(notice.message, AVAILABLE);

    state.dismiss_update();
    state.apply_event(update_status(Some("9.9.9"), AVAILABLE));
    let _ = state.open_settings(SettingsSection::General);
    state.disconnect("gone".to_string());
    state.disconnected = None;
    state.apply_event(update_status(Some("9.9.9"), AVAILABLE));
    assert_eq!(state.update, None, "the same version only once");
    assert_eq!(state.update_result.as_deref(), Some(AVAILABLE));

    state.apply_event(update_status(Some("10.0.0"), "newer"));
    assert_eq!(
        state.update.and_then(|notice| notice.latest).as_deref(),
        Some("10.0.0")
    );
}

#[test]
fn check_now_sends_check_for_update() {
    let mut state = GuiState::new("ws".to_string());
    assert_eq!(
        state.check_for_update(),
        Some(ClientCommand::CheckForUpdate)
    );
    assert!(state.update_check_pending);
    assert_eq!(state.check_for_update(), None, "one at a time");

    state.apply_event(update_status(None, "Zeal 0.1.0 is up to date."));
    assert!(!state.update_check_pending);
    assert_eq!(
        state.update_result.as_deref(),
        Some("Zeal 0.1.0 is up to date.")
    );

    assert!(state.check_for_update().is_some());
    state.apply_event(env(
        "",
        0,
        ServerEvent::CommandRejected {
            reason: "this program cannot check for updates".to_string(),
        },
    ));
    assert!(!state.update_check_pending);
    assert_eq!(
        state.update_result.as_deref(),
        Some("Rejected: this program cannot check for updates")
    );

    assert!(state.check_for_update().is_some());
    state.disconnect("gone".to_string());
    assert!(!state.update_check_pending, "no answer comes any more");
    assert_eq!(state.check_for_update(), None, "not connected");
}

#[test]
fn the_channel_is_saved_as_off_or_stable() {
    for channel in ["off", "stable"] {
        let mut state = GuiState::new("ws".to_string());
        state.apply_event(env(
            "",
            0,
            ServerEvent::SettingsSnapshot {
                raw_toml: "# mine\n[updates]\nchannel = \"off\"\n".into(),
                sha256: "abc".to_string(),
                provider_keys: Vec::new(),
                available_backends: Vec::new(),
                restart_required: Vec::new(),
                problem: None,
                sandbox_support: None,
            },
        ));
        let command = state.settings.build_set_config_value_command(
            "updates",
            "channel",
            &format!("\"{channel}\""),
        );
        let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = command else {
            panic!("expected UpdateSettings, got {command:?}");
        };
        assert_eq!(
            raw_toml.expose(),
            format!("# mine\n[updates]\nchannel = \"{channel}\"\n")
        );
    }
}
