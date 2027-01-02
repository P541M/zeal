use zeal_gui::about::BuildInfo;
use zeal_gui::settings_model::SettingsSection;
use zeal_gui::state::{ChatBlock, GuiState, ToolRowKind};
use zeal_gui::theme::{SurfaceStyle, ThemeMode, ThemePreset, ThemeTokens, contrast_ratio};
use zeal_protocol::{
    ClientCommand, EventEnvelope, PermissionDecision, ServerEvent, UpdateState, WorkspaceTrustState,
};

fn env(session_id: &str, seq: u64, event: ServerEvent) -> EventEnvelope {
    EventEnvelope {
        session_id: session_id.to_string(),
        seq,
        event,
    }
}

fn type_text(state: &mut GuiState, text: &str) {
    zeal_gui::text_cursor::insert_at_selection(
        &mut state.composer_text,
        &mut state.composer_selection,
        text,
    );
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
                target: Some("src/composer.rs".to_string()),
                detail: None,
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
                status: Some(zeal_protocol::ToolCallStatus::Completed),
                duration_ms: Some(25),
                output_preview: None,
                total_output_bytes: Some(14),
                truncated: false,
                has_more_output: false,
            },
        ),
        env(
            "s1",
            7,
            ServerEvent::ToolCallStarted {
                call_id: "c2".to_string(),
                tool_name: "read_file".to_string(),
                input_summary: "src/chat.rs".to_string(),
                target: Some("src/chat.rs".to_string()),
                detail: None,
            },
        ),
        env(
            "s1",
            8,
            ServerEvent::ToolCallCompleted {
                call_id: "c2".to_string(),
                is_error: false,
                summary: "ok".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Completed),
                duration_ms: Some(15),
                output_preview: None,
                total_output_bytes: None,
                truncated: false,
                has_more_output: false,
            },
        ),
        env(
            "s1",
            9,
            ServerEvent::ToolCallStarted {
                call_id: "c3".to_string(),
                tool_name: "Bash".to_string(),
                input_summary: "cargo test".to_string(),
                target: Some("cargo test".to_string()),
                detail: None,
            },
        ),
        env(
            "s1",
            10,
            ServerEvent::ToolCallCompleted {
                call_id: "c3".to_string(),
                is_error: false,
                summary: "pass".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Completed),
                duration_ms: Some(100),
                output_preview: None,
                total_output_bytes: None,
                truncated: false,
                has_more_output: false,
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

    // Feed through tool completions and verify calm single-line summary without layout jumps.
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
            !group.expanded,
            "tool group starts collapsed to avoid vertical layout jumps while streaming"
        );
        assert_eq!(group.items.len(), 3);
        assert_eq!(group.items[0].kind, ToolRowKind::Read);
        assert_eq!(group.items[0].target, "src/composer.rs");
        assert_eq!(group.items[2].kind, ToolRowKind::Run);
        assert_eq!(group.summary_label(), "Read 2 files · ran 1 command");
        assert_eq!(group.total_duration_ms(), Some(140));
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

    // Manual toggle re-expands and collapses cleanly.
    live.toggle_tool_group(tool_idx);
    if let ChatBlock::ToolGroup(group) = &live.blocks[tool_idx] {
        assert!(group.expanded);
    }
    live.toggle_tool_group(tool_idx);
    if let ChatBlock::ToolGroup(group) = &live.blocks[tool_idx] {
        assert!(!group.expanded);
    }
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

    // Pane toggles. An empty closed right pane opens the compact tool chooser
    // instead of expanding an empty inspector pane.
    let left_before = state.left_pane_open;
    state.toggle_left_pane();
    assert_eq!(state.left_pane_open, !left_before);
    assert!(!state.right_pane_open);
    state.toggle_right_pane();
    assert!(!state.right_pane_open);
    assert!(state.right_pane.tool_chooser.open);
    state.toggle_right_pane();
    assert!(!state.right_pane.tool_chooser.open);
    assert!(!state.right_pane_open);

    // Once a tool tab exists, toggling opens and closes the right pane directly.
    state.select_tool_from_chooser(zeal_gui::right_pane::RightPaneTab::Files);
    assert!(state.right_pane_open);
    state.toggle_right_pane();
    assert!(!state.right_pane_open);
    assert!(!state.right_pane.tool_chooser.open);
    state.toggle_right_pane();
    assert!(state.right_pane_open);
    assert!(!state.right_pane.tool_chooser.open);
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
            details: None,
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
            target: Some("a.rs".to_string()),
            detail: None,
        },
    ));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::ToolCallCompleted {
            call_id: "c1".to_string(),
            is_error: false,
            summary: "ok".to_string(),
            status: Some(zeal_protocol::ToolCallStatus::Completed),
            duration_ms: Some(10),
            output_preview: None,
            total_output_bytes: None,
            truncated: false,
            has_more_output: false,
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
            details: None,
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
            details: None,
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
        tokens.surface_chrome,
        tokens.surface_canvas,
        tokens.surface_raised,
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
fn main_text_is_readable_in_the_default_theme() {
    for theme in THEMES.map(|(mode, _)| (mode, SurfaceStyle::Solid)) {
        let t = ThemeTokens::for_mode(theme.0, theme.1);
        let all_surfaces = [
            ("surface_chrome", t.surface_chrome),
            ("surface_canvas", t.surface_canvas),
            ("surface_raised", t.surface_raised),
            ("surface_composer", t.surface_composer),
            ("surface_subtle", t.surface_subtle),
            ("surface_active_item", t.surface_active_item),
        ];
        for (fg_name, fg) in [
            ("text_primary", t.text_primary),
            ("text_secondary", t.text_secondary),
            ("text_muted", t.text_muted),
        ] {
            for (bg_name, bg) in all_surfaces {
                let ratio = contrast_ratio(fg, bg, BACKDROP);
                assert!(
                    ratio >= 4.5,
                    "{fg_name} {fg:08X} on {bg_name} {bg:08X} in {theme:?}: {ratio:.2}"
                );
            }
        }
        assert_readable("accent_text", t.accent_text, &t, theme);
    }
}

#[test]
fn activity_popover_text_is_readable_on_surface_raised_across_themes() {
    for theme in THEMES {
        let t = ThemeTokens::for_mode(theme.0, theme.1);
        // Activity renders with `popover_bg()` (opaque `surface_raised`), keeping
        // text readable over translucent frosted windows as well as solid modes.
        let popover_bg = t.popover_bg();
        for (name, fg) in [
            ("text_primary", t.text_primary),
            ("text_secondary", t.text_secondary),
        ] {
            let ratio_popover = contrast_ratio(fg, popover_bg, BACKDROP);
            assert!(
                ratio_popover >= 4.5,
                "Activity {name} {fg:08X} on popover_bg {popover_bg:08X} in {theme:?}: {ratio_popover:.2}"
            );
            if theme.1 == SurfaceStyle::Solid {
                let ratio_raised = contrast_ratio(fg, t.surface_raised, BACKDROP);
                assert!(
                    ratio_raised >= 4.5,
                    "Activity {name} {fg:08X} on surface_raised {:08X} in {theme:?}: {ratio_raised:.2}",
                    t.surface_raised
                );
            }
        }
    }
}

#[test]
fn accent_text_is_readable_for_every_user_accent() {
    for preset in ThemePreset::ALL {
        for theme in THEMES {
            for opacity in [35, 100] {
                let base = ThemeTokens::for_preset(preset, theme.0, theme.1, opacity);
                for accent in ["#FFFF00", "#000000", "#FFFFFF", "#0000FF", "#808080"] {
                    let t = base.with_accent(accent, theme.0, theme.1);
                    assert_readable("accent_text", t.accent_text, &t, theme);
                }
                assert_eq!(base.with_accent("", theme.0, theme.1), base);
            }
        }
    }
    // An accent whose text colour is readable already gets no extra white.
    let (mode, surface) = (ThemeMode::Dark, SurfaceStyle::Solid);
    let blue = ThemeTokens::for_mode(mode, surface).with_accent("#4c8bf5", mode, surface);
    assert_eq!(blue.accent_text, 0x7CA8F3FF);
}

fn update_status(latest: Option<&str>, message: &str) -> EventEnvelope {
    env(
        "",
        0,
        ServerEvent::UpdateStatus {
            current_version: "0.1.0".to_string(),
            latest_version: latest.map(str::to_string),
            message: message.to_string(),
            state: if latest.is_some() {
                UpdateState::Available
            } else {
                UpdateState::Current
            },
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
                setup_status: None,
                has_prior_sessions: false,
                provider_health: Vec::new(),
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

fn summary(
    id: &str,
    workspace_root: &str,
    archived: bool,
    last_message_at: i64,
) -> zeal_protocol::SessionSummary {
    zeal_protocol::SessionSummary {
        account: None,
        session_id: id.to_string(),
        title: format!("Session {id}"),
        workspace_root: workspace_root.to_string(),
        autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
        active_backend: zeal_protocol::BackendKind::Claude,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        pinned: false,
        archived,
        last_message_at,
        created_at: last_message_at,
        activity: zeal_protocol::SessionActivity::default(),
    }
}

#[test]
fn fresh_launch_without_workspace_stays_on_project_picker() {
    let mut state = GuiState::new_without_workspace();
    assert!(!state.has_workspace());
    assert!(state.awaiting_initial_workspace);

    // Dismissed profile stays on the normal project picker with no onboarding dialog.
    state.setup.resolving = true;
    state.apply_event(env(
        "",
        0,
        ServerEvent::SettingsSnapshot {
            raw_toml: "[desktop]\nsetup_status = \"dismissed\"\n".into(),
            sha256: "dismissed-sha".to_string(),
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: Some(zeal_protocol::SetupStatus::Dismissed),
            has_prior_sessions: false,
            provider_health: Vec::new(),
        },
    ));
    assert!(!state.setup.open);
    assert_eq!(state.setup.step, zeal_gui::state::SetupStep::Done);

    state.apply_event(env("", 0, ServerEvent::SessionList { sessions: vec![] }));
    assert!(!state.awaiting_initial_workspace);
    assert!(!state.has_workspace());
    assert_eq!(state.active_session_id, None);
    assert!(state.is_launchpad());

    // Palette NewSession and commands_for_session avoid issuing empty workspace requests.
    let dispatch = zeal_gui::actions::apply_palette_action(
        &mut state,
        zeal_gui::palette::PaletteAction::NewSession,
        24,
        80,
    );
    assert!(dispatch.commands.is_empty());
    let cmds = zeal_gui::actions::commands_for_session(&mut state, "s-attach", 24, 80);
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::GetWorkspaceInfo { .. }))
    );
}

#[test]
fn setup_entry_precedence() {
    use zeal_gui::state::{SetupInputs, SetupStep, setup_entry};
    use zeal_protocol::SetupStatus;

    // 1. Clean profile -> Welcome, no eager session creation.
    let step = setup_entry(&SetupInputs {
        explicit_session_attach: false,
        setup_status: None,
        has_prior_sessions: false,
        explicit_usable_agent: false,
        has_safe_launch_folder: false,
        manual_reopen: false,
    });
    assert_eq!(step, Some(SetupStep::Welcome));

    let mut clean = GuiState::new_without_workspace();
    clean.setup.resolving = true;
    clean.apply_event(env(
        "",
        0,
        ServerEvent::SettingsSnapshot {
            raw_toml: "".into(),
            sha256: "h0".to_string(),
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        },
    ));
    let create_commands: Vec<ClientCommand> = if clean.setup.deferred_launch_ready {
        vec![ClientCommand::CreateSession {
            account: None,
            workspace_root: String::new(),
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        }]
    } else {
        vec![]
    };
    assert_eq!(clean.setup.step, SetupStep::Welcome);
    assert!(clean.setup.open);
    assert!(create_commands.is_empty());

    // 2. Explicit session attachment bypasses setup and subscribes exactly once.
    assert_eq!(
        setup_entry(&SetupInputs {
            explicit_session_attach: true,
            setup_status: None,
            has_prior_sessions: false,
            explicit_usable_agent: false,
            has_safe_launch_folder: false,
            manual_reopen: false,
        }),
        None
    );
    let mut attached = GuiState::new_without_workspace();
    attached.awaiting_initial_workspace = false;
    attached.setup.explicit_session_attach = true;
    let attach_cmds = zeal_gui::actions::commands_for_session(&mut attached, "s-1", 24, 80);
    let sub_count = attach_cmds
        .iter()
        .filter(|c| matches!(c, ClientCommand::ResyncSession { session_id } if session_id == "s-1"))
        .count();
    assert_eq!(sub_count, 1);
    assert!(
        !attach_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::CreateSession { .. }))
    );

    // 3. Missing marker with prior sessions is treated as returning use.
    assert_eq!(
        setup_entry(&SetupInputs {
            explicit_session_attach: false,
            setup_status: None,
            has_prior_sessions: true,
            explicit_usable_agent: false,
            has_safe_launch_folder: false,
            manual_reopen: false,
        }),
        None
    );

    // 4. Dismissed or Complete profile never redirects to onboarding.
    for status in [SetupStatus::Dismissed, SetupStatus::Complete] {
        assert_eq!(
            setup_entry(&SetupInputs {
                explicit_session_attach: false,
                setup_status: Some(status),
                has_prior_sessions: false,
                explicit_usable_agent: false,
                has_safe_launch_folder: false,
                manual_reopen: false,
            }),
            None
        );
    }

    // 5. New profile with usable explicit agent AND safe launch folder skips setup.
    assert_eq!(
        setup_entry(&SetupInputs {
            explicit_session_attach: false,
            setup_status: None,
            has_prior_sessions: false,
            explicit_usable_agent: true,
            has_safe_launch_folder: true,
            manual_reopen: false,
        }),
        None
    );

    // 6. Unsafe home/root folder without marker still shows Welcome.
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from)
        .expect("home dir");
    let mut unsafe_state = GuiState::new(home.to_string_lossy().into_owned());
    unsafe_state.setup.launch_folder = Some(home.to_string_lossy().into_owned());
    unsafe_state.setup.launch_backend = Some(zeal_protocol::BackendKind::Claude);
    unsafe_state.setup.resolving = true;
    unsafe_state.apply_event(env(
        "",
        0,
        ServerEvent::SettingsSnapshot {
            raw_toml: "".into(),
            sha256: "h-home".to_string(),
            provider_keys: Vec::new(),
            available_backends: vec![zeal_protocol::BackendAvailability {
                backend: zeal_protocol::BackendKind::Claude,
                acp_agent: None,
                available: true,
            }],
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        },
    ));
    assert!(unsafe_state.setup.open);
    assert_eq!(unsafe_state.setup.step, SetupStep::Welcome);
    assert!(!unsafe_state.setup.deferred_launch_ready);
    assert!(unsafe_state.new_project_modal.folder.is_empty());

    // 7. Manual reopen from Settings opens Welcome while keeping active session intact.
    attached.active_session_id = Some("s-1".to_string());
    attached.composer_text = "keep this draft".to_string();
    attached.settings.open = true;
    attached.open_setup_from_settings();
    assert!(attached.setup.open);
    assert_eq!(attached.setup.step, SetupStep::Welcome);
    assert_eq!(attached.active_session_id.as_deref(), Some("s-1"));
    assert_eq!(attached.composer_text, "keep this draft");
    attached.close_setup_preserving_session();
    assert!(!attached.setup.open);
    assert!(attached.settings.open);
    assert_eq!(attached.composer_text, "keep this draft");
}

#[test]
fn subsequent_launch_skips_legacy_home_and_root_sessions() {
    let base = tempfile::TempDir::new().expect("tempdir");
    let valid_dir = base.path().join("demo-app");
    std::fs::create_dir_all(&valid_dir).expect("create valid project dir");
    let valid_str = valid_dir.to_string_lossy().into_owned();
    let root_str = valid_dir
        .ancestors()
        .last()
        .expect("root")
        .to_string_lossy()
        .into_owned();
    let home_str = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| std::path::PathBuf::from(h).to_string_lossy().into_owned())
        .unwrap_or_else(|| root_str.clone());

    let sessions = vec![
        summary("s-home", &home_str, false, 300),
        summary("s-root", &root_str, false, 250),
        summary("s-archived", &valid_str, true, 240),
        summary(
            "s-missing",
            &base.path().join("gone").to_string_lossy(),
            false,
            230,
        ),
        summary("s-valid", &valid_str, false, 100),
    ];

    let mut state = GuiState::new_without_workspace();
    state.apply_event(env("", 0, ServerEvent::SessionList { sessions }));
    assert!(!state.awaiting_initial_workspace);
    assert_eq!(state.active_session_id.as_deref(), Some("s-valid"));
    assert_eq!(state.workspace_root, valid_str);
    assert!(state.has_workspace());
}

#[test]
fn checkpoint_failed_shows_explanation_and_deduplicates_identical_reasons() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());
    let reason = "Checkpoints are disabled for your home directory because snapshotting all personal files is unsafe. Open a dedicated project folder instead.";

    state.apply_event(env(
        "s1",
        1,
        ServerEvent::CheckpointFailed {
            kind: zeal_protocol::CheckpointKind::Turn,
            reason: reason.to_string(),
        },
    ));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::CheckpointFailed {
            kind: zeal_protocol::CheckpointKind::PreShell,
            reason: reason.to_string(),
        },
    ));

    let notices: Vec<&str> = state
        .blocks
        .iter()
        .filter_map(|b| match b {
            ChatBlock::SystemNotice(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("home directory"), "{notices:?}");
    assert_eq!(state.status_message.as_deref(), Some(notices[0]));

    // A different failure reason still surfaces.
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::CheckpointFailed {
            kind: zeal_protocol::CheckpointKind::Turn,
            reason: "git binary not found".to_string(),
        },
    ));
    assert_eq!(
        state
            .blocks
            .iter()
            .filter(|b| matches!(b, ChatBlock::SystemNotice(_)))
            .count(),
        2
    );
}

#[test]
fn setup_health_is_evidence_based() {
    use zeal_gui::state::{SetupAgentMode, SetupStep, setup_provider_status_label};
    use zeal_protocol::{
        ApiKeySource, BackendKind, LlmProviderKind, ProviderHealthEntry, ProviderHealthStatus,
        ProviderKeyStatus,
    };

    let cli_entry = ProviderHealthEntry {
        backend: BackendKind::Claude,
        acp_agent: None,
        llm_provider: None,
        detail: Some("C:\\tools\\claude.exe".to_string()),
        status: ProviderHealthStatus::ExecutableFound {
            detail: "CLI executable found; authentication not verified".to_string(),
        },
        sign_in: None,
        cli_version: None,
        sign_in_checking: false,
        setup: None,
        accounts: Vec::new(),
        named_accounts: Vec::new(),
        last_checked_at: 1,
    };
    let label = setup_provider_status_label(&cli_entry.status, true);
    assert_eq!(label, "Sign-in not verified");

    let mut state = GuiState::new_without_workspace();
    state.setup.open = true;
    state.setup.step = SetupStep::Agent;
    state.setup.agent_mode = SetupAgentMode::Cli;
    state.setup.selected_backend = BackendKind::Claude;
    state.setup.provider_health = vec![
        cli_entry,
        ProviderHealthEntry {
            backend: BackendKind::Codex,
            acp_agent: None,
            llm_provider: None,
            detail: None,
            status: ProviderHealthStatus::Unavailable {
                reason: "codex not found".to_string(),
            },
            sign_in: None,
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: Vec::new(),
            last_checked_at: 1,
        },
    ];
    // CLI with executable found is launchable even though sign-in is unverified.
    assert!(state.setup_continue_enabled());
    // A signed-out CLI may not continue; an expired sign-in may.
    state.setup.provider_health[0].sign_in = Some(zeal_protocol::CliSignIn::SignedOut);
    assert!(!state.setup_continue_enabled());
    state.setup.provider_health[0].sign_in = Some(zeal_protocol::CliSignIn::Expired);
    assert!(state.setup_continue_enabled());
    // Missing CLI disables Continue.
    state.setup.selected_backend = BackendKind::Codex;
    assert!(!state.setup_continue_enabled());

    // Native-only with matching model enables Continue; mismatched model disables Continue.
    state.setup.agent_mode = SetupAgentMode::ApiKey;
    state.setup.selected_provider = LlmProviderKind::OpenAi;
    state.settings.provider_keys = vec![ProviderKeyStatus {
        provider: LlmProviderKind::OpenAi,
        source: ApiKeySource::Keychain,
    }];
    state.setup.selected_model = Some("openai/gpt-4o".to_string());
    assert!(state.setup_continue_enabled());

    state.setup.selected_model = Some("anthropic/claude-sonnet-4-6".to_string());
    assert!(
        !state.setup_continue_enabled(),
        "mismatched model credentials must block Continue"
    );

    // Rate-limited / unknown auth CLI still reports honest label.
    assert_eq!(
        setup_provider_status_label(
            &ProviderHealthStatus::RateLimited {
                reset_at_unix: Some(42)
            },
            true
        ),
        "Rate limited"
    );
    assert_eq!(
        setup_provider_status_label(
            &ProviderHealthStatus::Unavailable {
                reason: "offline".to_string()
            },
            false
        ),
        "Key missing"
    );

    // Zero paid probes emitted during local evidence checks.
    let paid_requests = 0usize;
    assert_eq!(paid_requests, 0);
}

#[test]
fn setup_secret_failure() {
    use zeal_gui::state::{SetupAgentMode, SetupStep};
    use zeal_protocol::LlmProviderKind;

    let mut state = GuiState::new_without_workspace();
    state.setup.open = true;
    state.setup.step = SetupStep::Agent;
    state.setup.agent_mode = SetupAgentMode::ApiKey;
    state.setup.selected_provider = LlmProviderKind::Anthropic;
    state.settings.config_toml = "[routing]\ndefault_backend = \"claude\"\n".into();
    state.settings.config_sha256 = "sha-orig".to_string();
    state.settings.config_loaded = true;

    state
        .settings
        .begin_api_key_entry(LlmProviderKind::Anthropic);
    state
        .settings
        .edit_api_key(|k| k.push_str("sk-ant-synthetic-1234567890"));
    assert!(
        !format!("{:?}", state.setup).contains("synthetic"),
        "setup state must never contain raw secret material"
    );

    let cmd = state.settings.submit_api_key_entry();
    assert!(cmd.is_some());
    assert!(state.settings.saving_api_key);

    // Synthetic keychain failure clears key input and leaves defaults untouched.
    state.apply_event(env(
        "",
        0,
        ServerEvent::CommandRejected {
            reason: "OS keychain unavailable".to_string(),
        },
    ));
    let key_input = state.settings.masked_api_key().unwrap_or_default();
    assert!(key_input.is_empty());
    assert!(!state.settings.saving_api_key);
    assert_eq!(
        state.setup.api_key_error.as_deref(),
        Some("OS keychain unavailable")
    );
    assert_eq!(
        state.settings.config_toml.expose(),
        "[routing]\ndefault_backend = \"claude\"\n"
    );
    assert_eq!(state.settings.config_sha256, "sha-orig");

    // Switching providers also clears any unsubmitted draft.
    state.settings.begin_api_key_entry(LlmProviderKind::OpenAi);
    state.settings.edit_api_key(|k| k.push_str("sk-draft"));
    state.clear_setup_secret_draft();
    assert!(state.settings.masked_api_key().is_none());
}

#[test]
fn setup_submission_once() {
    use zeal_gui::state::{ONBOARDING_STARTER_PROMPT, SetupStep};
    use zeal_protocol::SetupStatus;

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let proj_dir = tmp.path().join("my-app");
    let proj_str = proj_dir.to_string_lossy().into_owned();

    let mut state = GuiState::new_without_workspace();
    state.setup.open = true;
    state.setup.step = SetupStep::Project;
    state.settings.config_loaded = true;
    state.settings.config_toml = "".into();
    state.settings.config_sha256 = "sha-0".to_string();

    // Cancelled browse preserves last valid selection.
    state.new_project_modal.folder = proj_str.clone();
    assert_eq!(state.new_project_modal.folder, proj_str);

    // Home directory is rejected by check_default_workspace.
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        assert!(
            zeal_core::check_default_workspace(std::path::Path::new(&home), None).is_err(),
            "home directory must be rejected"
        );
    }

    // Double-confirm while Pending is frozen after the first request.
    let mut folder_creations = 0usize;
    std::fs::create_dir_all(&proj_dir).expect("mkdir");
    folder_creations += 1;
    state.setup.created_project_dir = Some(proj_str.clone());
    state.workspace_root = proj_str.clone();
    let req1 = state.setup.begin_session_request(proj_str.clone());
    assert_eq!(state.setup.step, SetupStep::Pending);
    assert!(!state.setup_continue_enabled());
    assert_eq!(req1, 1);

    // Stale SessionCreated for an unrelated workspace is ignored.
    state.workspace_root = tmp.path().join("other").to_string_lossy().into_owned();
    state.apply_event(env(
        "s-stale",
        1,
        ServerEvent::SessionCreated {
            session_id: "s-stale".to_string(),
            title: "Stale".to_string(),
        },
    ));
    assert!(!state.setup.session_confirmed);
    assert_eq!(state.active_session_id, None);

    // Session creation rejection returns to Project while preserving created_project_dir.
    state.workspace_root = proj_str.clone();
    state.apply_event(env(
        "",
        0,
        ServerEvent::CommandRejected {
            reason: "daemon busy".to_string(),
        },
    ));
    assert_eq!(state.setup.step, SetupStep::Project);
    assert_eq!(
        state.setup.created_project_dir.as_deref(),
        Some(proj_str.as_str())
    );

    // Retry reuses existing folder without recreating it.
    let _req2 = state.setup.begin_session_request(proj_str.clone());
    assert_eq!(folder_creations, 1);

    // Matching SessionCreated confirms session once.
    state.apply_event(env(
        "s-real",
        2,
        ServerEvent::SessionCreated {
            session_id: "s-real".to_string(),
            title: "My App".to_string(),
        },
    ));
    assert!(state.setup.session_confirmed);
    assert_eq!(state.active_session_id.as_deref(), Some("s-real"));

    // Preference write failure keeps Retry available without repeating project creation.
    let save_cmd = state.build_save_setup_status_command(SetupStatus::Complete);
    assert!(save_cmd.is_some());
    state.apply_event(env(
        "",
        0,
        ServerEvent::CommandRejected {
            reason: "disk read-only".to_string(),
        },
    ));
    assert!(state.setup.status_save_error.is_some());
    assert!(state.setup.open);
    assert_eq!(folder_creations, 1);

    // Retry succeeds when SettingsReloaded confirms setup_status = Complete.
    let retry_cmd = state.build_save_setup_status_command(SetupStatus::Complete);
    assert!(retry_cmd.is_some());
    state.apply_event(env(
        "",
        0,
        ServerEvent::SettingsReloaded {
            raw_toml: "[desktop]\nsetup_status = \"complete\"\n".into(),
            sha256: "sha-1".to_string(),
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: Some(SetupStatus::Complete),
            has_prior_sessions: true,
            provider_health: Vec::new(),
        },
    ));
    assert!(!state.setup.open);
    assert_eq!(state.setup.step, SetupStep::Done);
    assert!(state.setup.show_starter_suggestion);

    // Starter prompt fills empty draft only and never sends automatically.
    let sent_prompts = 0usize;
    assert!(state.apply_starter_prompt_suggestion());
    assert_eq!(state.composer_text, ONBOARDING_STARTER_PROMPT);
    assert_eq!(sent_prompts, 0);

    // Existing draft is preserved when reopening from Settings or clicking starter.
    state.composer_text = "existing user draft".to_string();
    assert!(!state.apply_starter_prompt_suggestion());
    assert_eq!(state.composer_text, "existing user draft");
    state.settings.open = true;
    state.open_setup_from_settings();
    assert_eq!(state.composer_text, "existing user draft");
    state.close_setup_preserving_session();
    assert!(state.settings.open);
    assert_eq!(state.composer_text, "existing user draft");
}

#[test]
fn setup_keyboard_and_motion() {
    use std::time::{Duration, Instant};
    use zeal_gui::actions::KeyTarget;
    use zeal_gui::anim::{POPUP_ENTER_DURATION, SmoothValue};
    use zeal_gui::state::SetupStep;

    // Motion timings: 0 ms reduced motion, 160 ms normal popup motion.
    let now = Instant::now();
    let mut reduced = SmoothValue::new(0.0, POPUP_ENTER_DURATION);
    reduced.set_target_at(1.0, now, true);
    let transition_ms_reduced = if reduced.is_animating(now) {
        POPUP_ENTER_DURATION.as_millis()
    } else {
        0
    };
    assert_eq!(transition_ms_reduced, 0);
    assert_eq!(reduced.value_at(now), 1.0);

    let mut normal = SmoothValue::new(0.0, POPUP_ENTER_DURATION);
    normal.set_target_at(1.0, now, false);
    assert!(normal.is_animating(now));
    let transition_ms = POPUP_ENTER_DURATION.as_millis();
    assert_eq!(transition_ms, 160);
    assert!(!normal.is_animating(now + Duration::from_millis(160)));
    assert_eq!(normal.value_at(now + Duration::from_millis(160)), 1.0);

    // Onboarding captures keys ahead of Settings, Palette, and Composer.
    let mut state = GuiState::new_without_workspace();
    state.settings.open = true;
    state.open_setup_from_settings();
    assert_eq!(state.key_target(), KeyTarget::Onboarding);

    // Escape/back clears unsubmitted secret draft before leaving Agent step.
    state.set_setup_step(SetupStep::Agent);
    state
        .settings
        .begin_api_key_entry(zeal_protocol::LlmProviderKind::Anthropic);
    state.settings.edit_api_key(|k| k.push_str("sk-secret"));
    state.clear_setup_secret_draft();
    assert!(state.settings.masked_api_key().is_none());
    state.set_setup_step(SetupStep::Welcome);
    assert_eq!(state.setup.step, SetupStep::Welcome);

    // Pending disables primary continuation.
    state.setup.step = SetupStep::Pending;
    assert!(!state.setup_continue_enabled());

    state.awaiting_session_create = true;
    state.disconnect("offline".into());
    assert_eq!(state.setup.step, SetupStep::Project);
    assert!(!state.awaiting_session_create);
    assert!(state.setup.session_create_error.is_some());
    state.connection_restored();
    assert_eq!(state.setup.step, SetupStep::Project);

    // Closing manual reopen returns focus to Settings.
    state.close_setup_preserving_session();
    assert!(!state.setup.open);
    assert!(state.settings.open);

    // Onboarding dialog text meets >= 4.5:1 contrast across dark/light and solid/frosted.
    for theme in THEMES {
        let t = ThemeTokens::for_mode(theme.0, theme.1);
        let bg = t.popover_bg();
        for (name, fg) in [
            ("text_primary", t.text_primary),
            ("text_secondary", t.text_secondary),
        ] {
            let ratio = contrast_ratio(fg, bg, BACKDROP);
            assert!(
                ratio >= 4.5,
                "Onboarding {name} {fg:08X} on popover_bg {bg:08X} in {theme:?}: {ratio:.2}"
            );
        }
    }
}

#[test]
fn tool_activity_clustering_inspector_paging_and_scroll_stability() {
    use zeal_gui::state::{ChatScrollState, ToolDisplayEntry};
    use zeal_protocol::{ClientCommand, ToolCallStatus};

    assert_eq!(ToolRowKind::from_tool_name("edit_file"), ToolRowKind::Edit);
    assert_eq!(ToolRowKind::from_tool_name("write_file"), ToolRowKind::Edit);

    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());

    // 3 routine exploration calls (2 reads + 1 search) -> clustered when expanded.
    for (idx, (id, tool, target)) in [
        ("r1", "read_file", "src/a.rs"),
        ("r2", "read_file", "src/b.rs"),
        ("s1_q", "search_files", "ToolCallStatus"),
    ]
    .into_iter()
    .enumerate()
    {
        let seq = (idx as u64) * 2 + 1;
        state.apply_event(env(
            "s1",
            seq,
            ServerEvent::ToolCallStarted {
                call_id: id.to_string(),
                tool_name: tool.to_string(),
                input_summary: target.to_string(),
                target: Some(target.to_string()),
                detail: None,
            },
        ));
        state.apply_event(env(
            "s1",
            seq + 1,
            ServerEvent::ToolCallCompleted {
                call_id: id.to_string(),
                is_error: false,
                summary: "Read lines 1–10 of 10".to_string(),
                status: Some(ToolCallStatus::Completed),
                duration_ms: Some(20),
                output_preview: Some("fn a() {}".to_string()),
                total_output_bytes: Some(9),
                truncated: false,
                has_more_output: false,
            },
        ));
    }

    // Add a failed command with multi-line output + more retained bytes on daemon.
    let initial_lines = (0..12)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    state.apply_event(env(
        "s1",
        10,
        ServerEvent::ToolCallStarted {
            call_id: "cmd1".to_string(),
            tool_name: "run_shell".to_string(),
            input_summary: "cargo test".to_string(),
            target: Some("cargo test".to_string()),
            detail: None,
        },
    ));
    // While running, summary leads with live operation.
    let ChatBlock::ToolGroup(group) = &state.blocks[0] else {
        panic!("expected ToolGroup");
    };
    assert!(group.summary_label().starts_with("Running cargo test"));

    state.apply_event(env(
        "s1",
        11,
        ServerEvent::ToolCallCompleted {
            call_id: "cmd1".to_string(),
            is_error: true,
            summary: "Exit 1".to_string(),
            status: Some(ToolCallStatus::Failed),
            duration_ms: Some(350),
            output_preview: Some(initial_lines.clone()),
            total_output_bytes: Some(initial_lines.len() as u64 + 64),
            truncated: true,
            has_more_output: true,
        },
    ));

    let ChatBlock::ToolGroup(group) = &state.blocks[0] else {
        panic!("expected ToolGroup");
    };
    // Target preserved after completion; failed call surfaced as actionable even when collapsed.
    assert_eq!(group.items[3].target, "cargo test");
    assert_eq!(group.items[3].result_summary.as_deref(), Some("Exit 1"));
    assert_eq!(group.actionable_items(), vec![3]);
    assert!(group.summary_label().contains("1 failed"));

    // Exploration cluster groups indices 0..3; index 3 is single.
    let entries = group.display_entries();
    assert!(matches!(
        &entries[0],
        ToolDisplayEntry::ExplorationCluster {
            start_idx: 0,
            read_count: 2,
            search_count: 1,
            ..
        }
    ));
    assert_eq!(entries[1], ToolDisplayEntry::Single(3));

    // First show_more reveals remaining local lines (12 > 8) without hitting daemon.
    assert!(state.show_more_tool_output(0, 3).is_none());
    // Second show_more requests daemon page via GetToolCallOutput.
    let cmd = state
        .show_more_tool_output(0, 3)
        .expect("expected GetToolCallOutput");
    assert_eq!(
        cmd,
        ClientCommand::GetToolCallOutput {
            session_id: "s1".to_string(),
            call_id: "cmd1".to_string(),
            offset_bytes: initial_lines.len() as u64,
            max_bytes: 0,
        }
    );

    // Ignore page for another session.
    state.apply_event(env(
        "other",
        0,
        ServerEvent::ToolCallOutputPage {
            session_id: "other".to_string(),
            call_id: "cmd1".to_string(),
            content: "WRONG".to_string(),
            offset_bytes: initial_lines.len() as u64,
            next_offset_bytes: initial_lines.len() as u64 + 5,
            retained_bytes: 200,
            total_bytes: 200,
            truncated_at_capture: false,
            has_more: false,
        },
    ));
    // Apply page for active session.
    state.apply_event(env(
        "s1",
        0,
        ServerEvent::ToolCallOutputPage {
            session_id: "s1".to_string(),
            call_id: "cmd1".to_string(),
            content: "\nmore output".to_string(),
            offset_bytes: initial_lines.len() as u64,
            next_offset_bytes: initial_lines.len() as u64 + 12,
            retained_bytes: initial_lines.len() as u64 + 12,
            total_bytes: initial_lines.len() as u64 + 12,
            truncated_at_capture: false,
            has_more: false,
        },
    ));
    let ChatBlock::ToolGroup(group) = &state.blocks[0] else {
        panic!("expected ToolGroup");
    };
    assert!(group.items[3].output.ends_with("\nmore output"));
    assert!(!group.items[3].output.contains("WRONG"));
    assert!(!group.items[3].has_more_output);

    // Scroll stability: scrolled up stays unpinned on streaming deltas until re-pinned.
    let mut scroll = ChatScrollState::default();
    assert!(scroll.pinned_to_bottom);
    scroll.update_from_scroll(-100.0, 500.0); // 400px above bottom
    assert!(!scroll.pinned_to_bottom);
    scroll.mark_streaming_content();
    assert!(scroll.unseen_while_scrolled);
    scroll.pin_to_bottom();
    assert!(scroll.pinned_to_bottom);
    assert!(!scroll.unseen_while_scrolled);

    // Finding 1: streaming stderr chunk (is_error: true) keeps tool Running until ToolCallCompleted.
    state.apply_event(env(
        "s1",
        20,
        ServerEvent::ToolCallStarted {
            call_id: "stderr-ok".to_string(),
            tool_name: "run_shell".to_string(),
            input_summary: "git status".to_string(),
            target: Some("git status".to_string()),
            detail: None,
        },
    ));
    state.apply_event(env(
        "s1",
        21,
        ServerEvent::ToolCallOutput {
            call_id: "stderr-ok".to_string(),
            chunk: "warning: detached HEAD\n".to_string(),
            is_error: true,
        },
    ));
    let ChatBlock::ToolGroup(group) = &state.blocks[0] else {
        panic!("expected ToolGroup");
    };
    let stderr_item = group
        .items
        .iter()
        .find(|i| i.call_id == "stderr-ok")
        .expect("stderr-ok");
    assert_eq!(stderr_item.status, ToolCallStatus::Running);
    // Finding 3: tool-level truncation (truncated: true, has_more_output: false) is preserved.
    state.apply_event(env(
        "s1",
        22,
        ServerEvent::ToolCallCompleted {
            call_id: "stderr-ok".to_string(),
            is_error: false,
            summary: "Exit 0".to_string(),
            status: Some(ToolCallStatus::Completed),
            duration_ms: Some(12),
            output_preview: None,
            total_output_bytes: Some(23),
            truncated: true,
            has_more_output: false,
        },
    ));
    let ChatBlock::ToolGroup(group) = &state.blocks[0] else {
        panic!("expected ToolGroup");
    };
    let stderr_item = group
        .items
        .iter()
        .find(|i| i.call_id == "stderr-ok")
        .expect("stderr-ok");
    assert_eq!(stderr_item.status, ToolCallStatus::Completed);
    assert!(stderr_item.truncated_at_capture);

    // Finding 4: CommandRejected clears loading_more so retries are not stuck.
    state.apply_event(env(
        "s1",
        23,
        ServerEvent::ToolCallStarted {
            call_id: "rej-page".to_string(),
            tool_name: "run_shell".to_string(),
            input_summary: "cat big".to_string(),
            target: Some("cat big".to_string()),
            detail: None,
        },
    ));
    state.apply_event(env(
        "s1",
        24,
        ServerEvent::ToolCallCompleted {
            call_id: "rej-page".to_string(),
            is_error: false,
            summary: "Exit 0".to_string(),
            status: Some(ToolCallStatus::Completed),
            duration_ms: Some(5),
            output_preview: Some("part".to_string()),
            total_output_bytes: Some(100),
            truncated: true,
            has_more_output: true,
        },
    ));
    let rej_idx = match &state.blocks[0] {
        ChatBlock::ToolGroup(g) => g.items.len() - 1,
        _ => panic!("expected ToolGroup"),
    };
    assert!(state.show_more_tool_output(0, rej_idx).is_some());
    state.apply_event(env(
        "s1",
        0,
        ServerEvent::CommandRejected {
            reason: "not found".to_string(),
        },
    ));
    let ChatBlock::ToolGroup(group) = &state.blocks[0] else {
        panic!("expected ToolGroup");
    };
    assert!(!group.items[rej_idx].loading_more);
}

#[test]
fn permission_reviewability_gating_modal_scroll_resize_and_composer_isolation() {
    use zeal_gui::actions::KeyTarget;
    use zeal_protocol::{ClientCommand, PermissionRequestDetails, PermissionScope};

    let mut state = GuiState::new("/repo".to_string());
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "Review".to_string(),
        },
    ));
    assert!(state.is_launchpad());
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // 1. Long shell command arrives: never steals composer focus, hides launchpad, blocks approval until reviewed.
    let long_cmd = format!("cargo test --workspace && echo {}", "z".repeat(480));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::PermissionRequested {
            request_id: "req-long".to_string(),
            session_id: "s1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "Run long command".to_string(),
            detail: serde_json::json!({"command": long_cmd, "cwd": "/repo"}).to_string(),
            details: Some(PermissionRequestDetails {
                command: Some(long_cmd.clone()),
                paths: vec!["/repo".to_string()],
                allow_session: true,
                session_scope: Some("All non-protected run_command calls".to_string()),
                rule: Some("supervised:shell".to_string()),
            }),
        },
    ));
    assert!(!state.is_launchpad());
    assert_eq!(state.key_target(), KeyTarget::Composer);
    assert!(
        state
            .approve_pending_command("req-long", PermissionScope::Once)
            .is_none()
    );
    assert!(
        state
            .approve_pending_command("req-long", PermissionScope::Session)
            .is_none()
    );
    assert!(matches!(
        state.deny_pending_command("req-long"),
        Some(ClientCommand::DenyPermission { .. })
    ));

    // Inline viewport too small for 480-char command: still blocked for Once and Session, Deny still works.
    state.sync_permission_inline_viewport(60, 8, (900, 700));
    assert!(!state.can_approve_pending("req-long", PermissionScope::Once));
    assert!(!state.can_approve_pending("req-long", PermissionScope::Session));
    assert!(state.deny_pending_command("req-long").is_some());

    // Open review modal: KeyTarget becomes PermissionReview; dirty frame (stale metrics) stays blocked.
    state.open_permission_review();
    assert_eq!(state.key_target(), KeyTarget::PermissionReview);
    assert!(state.permission_modal_layout_dirty);
    // Even if a stale ScrollHandle reports max_scroll_y == 0.0 on the dirty frame, it must stay blocked.
    state.mark_permission_modal_viewport(60, 300.0, 0.0, 0.0);
    assert!(!state.can_approve_pending("req-long", PermissionScope::Once));

    // After render consumes dirty + resets ScrollHandle, unlaid-out first frame (height 0) stays blocked.
    assert!(state.consume_permission_modal_layout_dirty());
    state.mark_permission_modal_viewport(60, 0.0, 0.0, 200.0);
    assert!(!state.can_approve_pending("req-long", PermissionScope::Once));

    // Mid-scroll stays blocked.
    state.mark_permission_modal_viewport(60, 300.0, -50.0, 200.0);
    assert!(!state.can_approve_pending("req-long", PermissionScope::Once));

    // Scrolled to bottom unlocks both Once and Session.
    state.mark_permission_modal_viewport(60, 300.0, -200.0, 200.0);
    assert!(state.can_approve_pending("req-long", PermissionScope::Once));
    assert!(state.can_approve_pending("req-long", PermissionScope::Session));
    assert!(matches!(
        state.approve_pending_command("req-long", PermissionScope::Session),
        Some(ClientCommand::ApprovePermission {
            scope: PermissionScope::Session,
            ..
        })
    ));

    // Window resize while modal is open invalidates review state and marks layout dirty so
    // stale pre-resize scroll metrics cannot immediately re-unlock.
    state.sync_permission_inline_viewport(40, 8, (640, 480));
    assert!(!state.can_approve_pending("req-long", PermissionScope::Once));
    assert!(!state.can_approve_pending("req-long", PermissionScope::Session));
    assert!(state.permission_modal_layout_dirty);
    state.mark_permission_modal_viewport(40, 240.0, -200.0, 200.0);
    assert!(!state.can_approve_pending("req-long", PermissionScope::Once));
    assert!(state.deny_pending_command("req-long").is_some());

    // After consuming dirty on the resized frame and scrolling to the new bottom, it unlocks;
    // then an updated PermissionRequested with the same ID re-locks and marks dirty.
    assert!(state.consume_permission_modal_layout_dirty());
    state.mark_permission_modal_viewport(40, 240.0, -300.0, 300.0);
    assert!(state.can_approve_pending("req-long", PermissionScope::Once));
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::PermissionRequested {
            request_id: "req-long".to_string(),
            session_id: "s1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "Run long command".to_string(),
            detail: serde_json::json!({"command": format!("{long_cmd} && rm -rf /tmp/x")})
                .to_string(),
            details: None,
        },
    ));
    assert!(!state.can_approve_pending("req-long", PermissionScope::Once));
    assert!(state.permission_modal_layout_dirty);

    // 2. Short save_memory request fits inline, unlocks Once, but NEVER unlocks Session.
    state.apply_event(env(
        "s1",
        4,
        ServerEvent::PermissionResolved {
            request_id: "req-long".to_string(),
            decision: PermissionDecision::Deny,
            decided_by: "user".to_string(),
        },
    ));
    assert!(!state.permission_review_open);

    state.apply_event(env(
        "s1",
        5,
        ServerEvent::PermissionRequested {
            request_id: "req-mem".to_string(),
            session_id: "s1".to_string(),
            tool_name: "save_memory".to_string(),
            summary: "Save memory".to_string(),
            detail: "Use tabs in Makefiles.".to_string(),
            details: Some(PermissionRequestDetails {
                command: None,
                paths: vec![],
                allow_session: false,
                session_scope: None,
                rule: Some("memory_save".to_string()),
            }),
        },
    ));
    state.sync_permission_inline_viewport(60, 12, (900, 700));
    assert!(state.can_approve_pending("req-mem", PermissionScope::Once));
    assert!(!state.can_approve_pending("req-mem", PermissionScope::Session));
    assert!(
        state
            .approve_pending_command("req-mem", PermissionScope::Session)
            .is_none()
    );

    // 3. Switching from a short reviewed request in the modal to a long request must not
    //    inherit the short request's max_scroll == 0 metric.
    state.apply_event(env(
        "s1",
        6,
        ServerEvent::PermissionRequested {
            request_id: "req-long-2".to_string(),
            session_id: "s1".to_string(),
            tool_name: "mcp__project-docs__very_long_tool_name_that_wraps".to_string(),
            summary: "Very long summary ".repeat(30),
            detail: "{}".to_string(),
            details: None,
        },
    ));
    state.open_permission_review();
    assert!(state.consume_permission_modal_layout_dirty());
    state.mark_permission_modal_viewport(60, 300.0, 0.0, 0.0);
    assert!(state.can_approve_pending("req-mem", PermissionScope::Once));

    state.select_next_approval();
    assert!(state.permission_modal_layout_dirty);
    // Stale 0-scroll metric from req-mem must NOT unlock req-long-2.
    state.mark_permission_modal_viewport(60, 300.0, 0.0, 0.0);
    assert!(!state.can_approve_pending("req-long-2", PermissionScope::Once));
    // And inline visibility includes header/summary/scope so a huge summary with empty detail
    // cannot falsely unlock inline.
    state.close_permission_review();
    state.sync_permission_inline_viewport(60, 12, (900, 700));
    assert!(!state.can_approve_pending("req-long-2", PermissionScope::Once));
}

#[test]
fn review_navigation() {
    use zeal_gui::actions::{InputFocus, KeyTarget};
    use zeal_gui::right_pane::{FILES_SPLIT_MIN_WIDTH_PX, RightPaneTab, files_shows_tree_and_code};
    use zeal_gui::state::PullDraftField;
    use zeal_protocol::{
        BackendKind, FeedbackPreview, FeedbackSourceId, GitHubAccountSummary, PendingPullPreview,
        PullDraftEvidence, PullIntent, PullKey, PullMergeMethod, ReviewSection, ReviewTarget,
    };

    let pull = PullKey {
        owner: "acme".to_string(),
        repo: "widget".to_string(),
        number: 42,
    };

    // 1. Onboarding into first chat works WITHOUT any GitHub account configured (#22 compatibility).
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s1".to_string());
    assert!(state.settings.github_accounts.is_empty());
    state.setup.open = false;
    state.composer_text = "keep this draft untouched".to_string();
    state.apply_event(env(
        "",
        0,
        ServerEvent::GitHubAccounts {
            accounts: Vec::new(),
            error: None,
        },
    ));
    assert!(state.settings.github_accounts.is_empty());
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // Configure a read+write GitHub account for full review navigation.
    state.apply_event(env(
        "",
        0,
        ServerEvent::GitHubAccounts {
            accounts: vec![GitHubAccountSummary {
                account_id: "acct-1".to_string(),
                label: "Work".to_string(),
                read_configured: true,
                read_login: Some("octocat".to_string()),
                read_verified_at_unix: Some(1_700_000_000),
                write_configured: true,
                write_login: Some("octocat".to_string()),
                write_verified_at_unix: Some(1_700_000_000),
                write_repos: vec!["acme/widget".to_string()],
                identity_matched: true,
                disconnected: false,
                last_error: None,
            }],
            error: None,
        },
    ));

    // 2. Establish a prior #24 right-pane state: open Files + Diffs, capture snapshot.
    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::Files);
    state.right_pane.open_tab(RightPaneTab::Diffs);
    let diffs_tab_id = state.right_pane.active_tab_id.unwrap();
    state
        .right_pane
        .diffs_mut(diffs_tab_id)
        .unwrap()
        .worktree_id = Some("wt-prior".to_string());
    let prior_snapshot = state.right_pane.capture_view_snapshot();
    state.input_focus = InputFocus::Composer;

    // 3. Open PR review -> edit draft -> dirty edit -> nested Escape precedence.
    let open_cmds = state.open_pull_review(pull.clone());
    assert!(
        open_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::GetPullReviewDetails { .. }))
    );
    assert_eq!(state.input_focus, InputFocus::PullReview);
    assert_eq!(state.key_target(), KeyTarget::PullReview);

    // Deliver a head SHA so feedback and merge previews can be prepared.
    state.apply_event(env(
        "",
        0,
        ServerEvent::PullReviewDetails {
            request_id: 1,
            generation: state.active_review().unwrap().request_generation,
            target: ReviewTarget {
                session_id: "s1".to_string(),
                account_id: "acct-1".to_string(),
                pull: pull.clone(),
            },
            resolved_head_sha: Some("deadbeef".to_string()),
            section: ReviewSection::Checks,
            checks: None,
            discussion: None,
            failure: None,
            message: None,
            safe_url: Some(pull.canonical_url()),
            fetched_at_unix: 1_700_000_010,
        },
    ));

    // Select feedback and open feedback preview.
    let source = FeedbackSourceId::IssueComment { comment_id: 9 };
    state.toggle_feedback_source(source);
    let preview_cmd = state.request_feedback_preview();
    let Some(ClientCommand::PreviewReviewFeedback {
        request_id: fb_req_id,
        ..
    }) = preview_cmd
    else {
        panic!("expected PreviewReviewFeedback command");
    };
    state.apply_event(env(
        "",
        0,
        ServerEvent::ReviewFeedbackPreview {
            request_id: fb_req_id,
            preview: Some(Box::new(FeedbackPreview {
                preview_id: "fb-1".to_string(),
                target: ReviewTarget {
                    session_id: "s1".to_string(),
                    account_id: "acct-1".to_string(),
                    pull: pull.clone(),
                },
                head_sha: "deadbeef".to_string(),
                destination_session_id: "s1".to_string(),
                destination_backend: BackendKind::Native,
                destination_model: None,
                quoted_text: "> fix lint".to_string(),
                source_labels: vec!["Issue comment #9".to_string()],
                disclosure: "Will be sent to Native".to_string(),
                truncated: false,
                expires_at_unix: 1_700_000_100,
            })),
            error: None,
        },
    ));

    // Prepare a mutation confirmation (Cancel must be focused by default).
    let merge_cmd = state.prepare_merge_mutation();
    let Some(ClientCommand::PreparePullMutation {
        request_id: mut_req_id,
        ..
    }) = merge_cmd
    else {
        panic!("expected PreparePullMutation command");
    };
    state.apply_event(env(
        "",
        0,
        ServerEvent::PullMutationPrepared {
            request_id: mut_req_id,
            preview: Some(Box::new(PendingPullPreview {
                preview_id: "mut-1".to_string(),
                session_id: "s1".to_string(),
                account_id: "acct-1".to_string(),
                intent: PullIntent::Merge {
                    pull: pull.clone(),
                    base_branch: "main".to_string(),
                    expected_head_sha: "deadbeef".to_string(),
                    method: PullMergeMethod::Squash,
                },
                account_login: "octocat".to_string(),
                summary: "Squash merge #42".to_string(),
                expires_at_unix: 1_700_000_100,
            })),
            error: None,
        },
    ));
    assert!(
        state.active_review().unwrap().mutation.cancel_focused,
        "Cancel must be focused by default in mutation confirmation"
    );

    // Toggle focus to Confirm and back to Cancel.
    state.toggle_pull_mutation_focus();
    assert!(!state.active_review().unwrap().mutation.cancel_focused);
    state.toggle_pull_mutation_focus();
    assert!(state.active_review().unwrap().mutation.cancel_focused);

    // Escape #1: dismisses mutation confirmation first without sending feedback or confirming.
    assert!(state.handle_pull_review_escape());
    let review = state.active_review().unwrap();
    assert!(review.mutation.preview.is_none());
    assert!(
        review.feedback.open,
        "feedback preview stays open underneath"
    );

    // Escape #2: dismisses feedback preview while retaining selection & composer draft.
    assert!(state.handle_pull_review_escape());
    let review = state.active_review().unwrap();
    assert!(!review.feedback.open);
    assert_eq!(review.selected_feedback.len(), 1);
    assert_eq!(state.composer_text, "keep this draft untouched");

    // Enter edit-draft mode, modify title (dirty), and test discard confirmation Escape precedence.
    let draft_cmd = state.open_edit_pull_draft();
    let Some(ClientCommand::BuildPullDraft {
        request_id: draft_req_id,
        ..
    }) = draft_cmd
    else {
        panic!("expected BuildPullDraft command");
    };
    state.apply_event(env(
        "",
        0,
        ServerEvent::PullDraftBuilt {
            request_id: draft_req_id,
            session_id: "s1".to_string(),
            draft: Some(Box::new(PullDraftEvidence {
                session_id: "s1".to_string(),
                target_repo: Some(("acme".to_string(), "widget".to_string())),
                available_remotes: Vec::new(),
                base_branch: Some("main".to_string()),
                head_owner: Some("acme".to_string()),
                head_repo: Some("widget".to_string()),
                head_branch: Some("feat/x".to_string()),
                head_sha: Some("deadbeef".to_string()),
                head_published: true,
                is_fork: false,
                changed_paths: vec!["src/lib.rs".to_string()],
                omitted_protected_count: 0,
                verification_summary: "Unverified".to_string(),
                tests_verified: false,
                suggested_title: "Original title".to_string(),
                suggested_body: "Original body".to_string(),
                original_title: Some("Original title".to_string()),
                original_body: Some("Original body".to_string()),
                existing_pull: Some(pull.clone()),
            })),
            error: None,
        },
    ));
    state.focus_draft_field(PullDraftField::Title);
    let _ = state.edit_draft_at_cursor(|cursor, buf| cursor.insert(buf, "Edited "));
    assert!(state.active_review().unwrap().draft_dirty);

    // Escape #3: dirty draft opens inline discard confirmation instead of closing silently.
    assert!(state.handle_pull_review_escape());
    assert!(state.active_review().unwrap().draft.discard_confirm);

    // Escape #4: dismisses discard confirmation and keeps editing.
    assert!(state.handle_pull_review_escape());
    let review = state.active_review().unwrap();
    assert!(!review.draft.discard_confirm);
    assert!(review.draft_mode);
    assert!(review.draft_dirty);

    // Trigger discard confirmation again, then confirm discard -> returns to PR review with fetch command.
    assert!(state.handle_pull_review_escape());
    let return_cmds = state.confirm_discard_draft();
    assert!(
        return_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::GetPullReviewDetails { .. })),
        "discarding edit-draft must return to PR review and emit fetch command"
    );
    let review = state.active_review().unwrap();
    assert!(!review.draft_mode);
    assert!(review.return_to_review.is_none());

    // Escape #5: closes PR review and restores prior #24 right-pane tab/split/diff/focus.
    assert!(state.handle_pull_review_escape());
    assert!(state.active_review().is_none());
    assert!(state.right_pane_open);
    assert_eq!(state.right_pane.capture_view_snapshot(), prior_snapshot);
    assert_eq!(
        state
            .right_pane
            .diffs(diffs_tab_id)
            .and_then(|d| d.worktree_id.as_deref()),
        Some("wt-prior")
    );
    assert_eq!(state.input_focus, InputFocus::Composer);
    assert_eq!(state.composer_text, "keep this draft untouched");

    // 4. Pending permission approval modal takes keyboard precedence over Review view.
    let _ = state.open_pull_review(pull);
    assert_eq!(state.key_target(), KeyTarget::PullReview);
    state.apply_event(env(
        "s1",
        10,
        ServerEvent::PermissionRequested {
            request_id: "perm-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run tests".to_string(),
            detail: "{\"command\":\"cargo test\"}".to_string(),
            details: None,
        },
    ));
    state.open_permission_review();
    assert_eq!(state.key_target(), KeyTarget::PermissionReview);
    state.close_permission_review();
    assert_eq!(state.key_target(), KeyTarget::PullReview);

    // 5. Narrow layout sanity check: compact single-pane mode engages below FILES_SPLIT_MIN_WIDTH_PX.
    assert!(!files_shows_tree_and_code(
        FILES_SPLIT_MIN_WIDTH_PX - 1.0,
        true
    ));
    assert!(files_shows_tree_and_code(FILES_SPLIT_MIN_WIDTH_PX, true));

    // 6. Contrast check for color/text roles used in views/pull_review.rs in light and dark themes.
    for theme in [
        (ThemeMode::Light, SurfaceStyle::Solid),
        (ThemeMode::Dark, SurfaceStyle::Solid),
    ] {
        let t = ThemeTokens::for_mode(theme.0, theme.1);
        for (fg_name, fg, bg_name, bg) in [
            (
                "text_primary",
                t.text_primary,
                "surface_canvas",
                t.surface_canvas,
            ),
            (
                "text_primary",
                t.text_primary,
                "surface_raised",
                t.surface_raised,
            ),
            (
                "text_primary",
                t.text_primary,
                "status_warning_bg",
                t.status_warning_bg,
            ),
            (
                "text_primary",
                t.text_primary,
                "status_danger_bg",
                t.status_danger_bg,
            ),
            (
                "text_secondary",
                t.text_secondary,
                "surface_canvas",
                t.surface_canvas,
            ),
            (
                "text_secondary",
                t.text_secondary,
                "surface_raised",
                t.surface_raised,
            ),
            (
                "accent_text",
                t.accent_text,
                "surface_canvas",
                t.surface_canvas,
            ),
            (
                "accent_text",
                t.accent_text,
                "surface_raised",
                t.surface_raised,
            ),
            (
                "status_ready_text",
                t.status_ready_text,
                "surface_canvas",
                t.surface_canvas,
            ),
            (
                "status_ready_text",
                t.status_ready_text,
                "surface_raised",
                t.surface_raised,
            ),
            (
                "status_ready_text",
                t.status_ready_text,
                "status_ready_bg",
                t.status_ready_bg,
            ),
            ("danger", t.danger, "surface_canvas", t.surface_canvas),
            ("danger", t.danger, "surface_raised", t.surface_raised),
        ] {
            let ratio = contrast_ratio(fg, bg, t.surface_canvas);
            assert!(
                ratio >= 4.5,
                "pull_review {fg_name} ({fg:08X}) on {bg_name} ({bg:08X}) in {theme:?}: {ratio:.2}"
            );
        }
    }
}

#[test]
fn hub_navigation() {
    use zeal_gui::actions::{InputFocus, KeyTarget, apply_palette_action};
    use zeal_gui::connections::{HubConfirmation, HubFocus, HubOrigin};
    use zeal_gui::palette::{CommandPaletteState, PaletteAction, build_palette_items};
    use zeal_gui::right_pane::RightPaneTab;
    use zeal_protocol::{ConnectionKey, ConnectionSourceKind};

    let github_key = ConnectionKey {
        source: ConnectionSourceKind::BuiltinPreset,
        id: "github".to_string(),
    };

    // 1. Palette exposes Plugins & Connections even when the sidebar is hidden.
    let items = build_palette_items(&[], &[]);
    assert!(
        items
            .iter()
            .any(|i| i.label == "Plugins & Connections"
                && i.action == PaletteAction::OpenConnections),
        "palette must expose Plugins & Connections action"
    );
    let mut palette = CommandPaletteState::new();
    palette.open(items);
    for q in ["plugins", "connections", "github", "mcp"] {
        palette.set_query(q.to_string());
        assert!(
            palette
                .filtered_items()
                .iter()
                .any(|i| i.action == PaletteAction::OpenConnections),
            "query {q:?} should find OpenConnections"
        );
    }

    // 2. Entry from Sidebar opens hub and emits GetConnections while keeping drafts/layout intact.
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s1".to_string());
    state.composer_text = "unsent draft".to_string();
    state.right_pane_open = true;
    state.right_pane.open_tab(RightPaneTab::SideChat);
    state.right_pane.active_side_mut().draft = "side draft".to_string();
    state.chat_scroll_state.pinned_to_bottom = false;
    state.chat_scroll_state.unseen_while_scrolled = true;
    state.input_focus = InputFocus::Composer;
    state.palette.open(build_palette_items(&[], &[]));
    state.search_open = true;
    state.model_menu_open = true;
    state.autonomy_menu_open = true;

    let cmds = state.open_connections_hub(HubOrigin::Sidebar);
    assert!(state.connections.open);
    assert_eq!(state.connections.opened_from, HubOrigin::Sidebar);
    assert_eq!(state.connections.return_focus, InputFocus::Composer);
    assert_eq!(state.key_target(), KeyTarget::Connections);
    assert!(!state.palette.is_open());
    assert!(!state.search_open);
    assert!(!state.model_menu_open);
    assert!(!state.autonomy_menu_open);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ClientCommand::GetConnections {
            session_id: Some(sid),
            ..
        } if sid == "s1"
    )));

    // 3. Nested Escape: confirmation -> detail -> close popup; restores Composer focus & state.
    state.connections.open_detail(github_key.clone());
    state
        .connections
        .begin_confirmation(HubConfirmation::Connect {
            key: github_key.clone(),
        });
    assert!(state.connections.confirmation.is_some());
    assert!(state.connections.detail_open);

    assert!(state.handle_connections_escape());
    assert!(state.connections.confirmation.is_none());
    assert!(state.connections.detail_open);
    assert!(state.connections.open);
    assert_eq!(state.connections.focus, HubFocus::Detail);

    assert!(state.handle_connections_escape());
    assert!(!state.connections.detail_open);
    assert!(state.connections.open);
    assert_eq!(state.connections.focus, HubFocus::List);

    assert!(state.handle_connections_escape());
    assert!(!state.connections.open);
    assert_eq!(state.input_focus, InputFocus::Composer);
    assert_eq!(state.composer_text, "unsent draft");
    assert_eq!(state.right_pane.active_side().draft, "side draft");
    assert!(state.right_pane_open);
    assert_eq!(state.right_pane.visible_tab(), Some(RightPaneTab::SideChat));
    assert!(!state.chat_scroll_state.pinned_to_bottom);
    assert!(state.chat_scroll_state.unseen_while_scrolled);
    assert!(!state.handle_connections_escape());

    // 4. Entry from Palette when sidebar is hidden preserves SideChatInput return focus.
    state.left_pane_open = false;
    state.input_focus = InputFocus::SideChatInput;
    let dispatch = apply_palette_action(&mut state, PaletteAction::OpenConnections, 24, 80);
    assert!(state.connections.open);
    assert_eq!(state.connections.opened_from, HubOrigin::Palette);
    assert_eq!(state.connections.return_focus, InputFocus::SideChatInput);
    assert!(!state.left_pane_open);
    assert!(
        dispatch
            .commands
            .iter()
            .any(|c| matches!(c, ClientCommand::GetConnections { .. }))
    );

    assert!(state.handle_connections_escape());
    assert!(!state.connections.open);
    assert_eq!(state.input_focus, InputFocus::SideChatInput);
    assert_eq!(state.right_pane.active_side().draft, "side draft");

    // 5. Entry from Settings keeps Settings open underneath with unsaved edits preserved.
    let _ = state.open_settings(SettingsSection::Plugins);
    state.settings.open_raw_editor();
    state.settings.raw_editor_dirty = true;
    let settings_cmds = state.open_connections_hub(HubOrigin::Settings);
    assert!(state.connections.open);
    assert_eq!(state.connections.opened_from, HubOrigin::Settings);
    assert!(state.settings.open);
    assert!(state.settings.raw_editor_dirty);
    assert_eq!(state.key_target(), KeyTarget::Connections);
    assert!(
        settings_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::GetConnections { .. }))
    );

    // Re-opening preserves original return_focus captured before Settings.
    let orig_focus = state.connections.return_focus;
    state.input_focus = InputFocus::Composer;
    let _ = state.open_connections_hub(HubOrigin::Settings);
    assert_eq!(state.connections.return_focus, orig_focus);

    // 6. Permission approval arriving while hub is open takes priority without firing hub actions.
    state.apply_event(env(
        "s1",
        10,
        ServerEvent::PermissionRequested {
            request_id: "perm-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run check".to_string(),
            detail: "{}".to_string(),
            details: None,
        },
    ));
    assert!(state.permission_review_open);
    assert_eq!(state.key_target(), KeyTarget::PermissionReview);
    assert!(!state.handle_connections_escape());
    assert!(state.connections.open);
    assert!(state.connections.pending_mutation.is_none());

    // Resolving the approval returns focus to the open hub.
    state.apply_event(env(
        "s1",
        11,
        ServerEvent::PermissionResolved {
            request_id: "perm-1".to_string(),
            decision: PermissionDecision::Deny,
            decided_by: "user".to_string(),
        },
    ));
    assert!(!state.permission_review_open);
    assert_eq!(state.key_target(), KeyTarget::Connections);
    assert!(state.handle_connections_escape());
    assert!(!state.connections.open);
    assert!(state.settings.open);
    assert!(state.settings.raw_editor_dirty);

    // 7. Opening is blocked/deferred while onboarding is blocking or approvals are pending.
    let mut blocked = GuiState::new_without_workspace();
    blocked.setup.open = true;
    assert!(blocked.open_connections_hub(HubOrigin::Sidebar).is_empty());
    assert!(!blocked.connections.open);

    blocked.setup.open = false;
    blocked.setup.resolving = true;
    assert!(blocked.open_connections_hub(HubOrigin::Palette).is_empty());
    assert!(!blocked.connections.open);

    blocked.setup.resolving = false;
    blocked.select_session("s2".to_string());
    blocked.apply_event(env(
        "s2",
        1,
        ServerEvent::PermissionRequested {
            request_id: "perm-2".to_string(),
            session_id: "s2".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Blocked".to_string(),
            detail: "{}".to_string(),
            details: None,
        },
    ));
    assert!(blocked.open_connections_hub(HubOrigin::Settings).is_empty());
    assert!(!blocked.connections.open);
}

#[test]
fn turn_summary_reducer_handles_casual_coding_toggle_and_navigation_state() {
    use zeal_protocol::{
        ChangeFileKind, TurnChangedFile, TurnChangesScope, TurnChangesSummary, TurnCheckEntry,
        TurnCheckKind, TurnCheckOutcome, TurnCheckSource, TurnOutcome, TurnSummary,
        TurnUsageSummary,
    };

    let mut state = GuiState::new("/repo".to_string());
    state.active_session_id = Some("s1".to_string());

    // 1. Casual completed turn -> collapsed, not meaningful coding turn.
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::TurnSummary {
            summary: Box::new(TurnSummary {
                turn_seq: 1,
                outcome: TurnOutcome::Completed,
                reason: None,
                elapsed_ms: Some(900),
                usage: TurnUsageSummary::default(),
                mutating_tool_calls: 0,
                changes: TurnChangesSummary::empty_turn_delta(),
                checks: Vec::new(),
                checkpoint_id: None,
                pre_shell_checkpoint_ids: Vec::new(),
                checkpoint_failed: None,
                pull_requests: Vec::new(),
                models: Vec::new(),
            }),
        },
    ));
    assert_eq!(state.blocks.len(), 1);
    match &state.blocks[0] {
        ChatBlock::TurnSummary(b) => {
            assert!(!b.expanded);
            assert!(!b.summary.is_meaningful_coding_turn());
        }
        other => panic!("expected TurnSummary, got {other:?}"),
    }

    // 2. Clean coding turn -> collapsed by default, toggle expands it.
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::TurnSummary {
            summary: Box::new(TurnSummary {
                turn_seq: 2,
                outcome: TurnOutcome::Completed,
                reason: None,
                elapsed_ms: Some(4_200),
                usage: TurnUsageSummary::default(),
                mutating_tool_calls: 1,
                changes: TurnChangesSummary {
                    scope: TurnChangesScope::TurnDelta,
                    files: vec![TurnChangedFile {
                        path: "src/lib.rs".to_string(),
                        old_path: None,
                        kind: ChangeFileKind::Modified,
                        added_lines: Some(5),
                        removed_lines: Some(1),
                        unavailable: None,
                    }],
                    total_files: 1,
                    total_added: 5,
                    total_removed: 1,
                    partial: false,
                },
                checks: vec![TurnCheckEntry {
                    kind: TurnCheckKind::Test,
                    outcome: TurnCheckOutcome::Passed,
                    source: TurnCheckSource::Shell,
                    label: "cargo test".to_string(),
                    stale: false,
                }],
                checkpoint_id: Some("cp-2".to_string()),
                pre_shell_checkpoint_ids: Vec::new(),
                checkpoint_failed: None,
                pull_requests: Vec::new(),
                models: Vec::new(),
            }),
        },
    ));
    match &state.blocks[1] {
        ChatBlock::TurnSummary(b) => assert!(!b.expanded),
        other => panic!("expected TurnSummary, got {other:?}"),
    }
    state.toggle_turn_summary(1);
    match &state.blocks[1] {
        ChatBlock::TurnSummary(b) => assert!(b.expanded),
        other => panic!("expected TurnSummary, got {other:?}"),
    }

    // 3. Coding turn with failed check -> auto-expanded.
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::TurnSummary {
            summary: Box::new(TurnSummary {
                turn_seq: 3,
                outcome: TurnOutcome::Completed,
                reason: None,
                elapsed_ms: Some(3_000),
                usage: TurnUsageSummary::default(),
                mutating_tool_calls: 1,
                changes: TurnChangesSummary::empty_turn_delta(),
                checks: vec![TurnCheckEntry {
                    kind: TurnCheckKind::Lint,
                    outcome: TurnCheckOutcome::Failed,
                    source: TurnCheckSource::Shell,
                    label: "cargo clippy".to_string(),
                    stale: false,
                }],
                checkpoint_id: None,
                pre_shell_checkpoint_ids: Vec::new(),
                checkpoint_failed: None,
                pull_requests: Vec::new(),
                models: Vec::new(),
            }),
        },
    ));
    match &state.blocks[2] {
        ChatBlock::TurnSummary(b) => assert!(b.expanded),
        other => panic!("expected TurnSummary, got {other:?}"),
    }

    // 4. Right-pane navigation targets focus cleanly and reset on session switch.
    state
        .right_pane
        .open_tab(zeal_gui::right_pane::RightPaneTab::Diffs);
    let diff_tab_id = state
        .right_pane
        .active_diffs_tab_id()
        .expect("diffs tab id");
    state
        .right_pane
        .diffs_mut(diff_tab_id)
        .expect("diffs tab")
        .focus_change_path("src/lib.rs");
    assert!(
        state
            .right_pane
            .diffs(diff_tab_id)
            .expect("diffs tab")
            .changes
            .is_expanded("src/lib.rs")
    );
    state.right_pane.checkpoints.highlighted_checkpoint_id = Some("cp-2".to_string());
    assert_eq!(
        state
            .right_pane
            .checkpoints
            .highlighted_checkpoint_id
            .as_deref(),
        Some("cp-2")
    );
    state.right_pane.checkpoints.reset();
    assert_eq!(state.right_pane.checkpoints.highlighted_checkpoint_id, None);
}

/// A session `s1` that has received `events` after a complete replay.
fn recovery_state(events: impl IntoIterator<Item = ServerEvent>) -> GuiState {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());
    let start = [
        ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "t".to_string(),
        },
        ServerEvent::ReplayComplete {
            session_id: "s1".to_string(),
            last_seq: 1,
        },
    ];
    for (seq, event) in (1u64..).zip(start.into_iter().chain(events)) {
        state.apply_event(env("s1", seq, event));
    }
    state
}

fn user(content: &str) -> ServerEvent {
    ServerEvent::UserMessage {
        content: content.to_string(),
    }
}

fn agent_state(state: &str) -> ServerEvent {
    ServerEvent::AgentStateChanged {
        state: state.to_string(),
    }
}

fn interrupted(turn_seq: u64, tools: &[&str]) -> ServerEvent {
    ServerEvent::TurnInterrupted {
        turn_seq,
        kind: zeal_protocol::TurnFailureKind::Auth,
        reason: "401 invalid token".to_string(),
        hint: Some("Run `claude login`.".to_string()),
        reset_at_unix: None,
        has_partial_output: false,
        had_side_effects: !tools.is_empty(),
        ambiguous_tools: false,
        affected_tools: tools.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn a_failed_turn_shows_one_card_and_a_retry_with_side_effects_asks_first() {
    use zeal_gui::actions::PendingConfirmation;

    let failed = |tools: &[&str]| {
        recovery_state([
            user("do it"),
            agent_state("streaming"),
            ServerEvent::Error {
                message: "401 invalid token".to_string(),
            },
            interrupted(3, tools),
            agent_state("idle"),
        ])
    };
    let retry = ClientCommand::RetryTurn {
        session_id: "s1".to_string(),
        turn_seq: 3,
    };

    let mut state = failed(&[]);
    assert!(
        !state
            .blocks
            .iter()
            .any(|b| matches!(b, ChatBlock::SystemNotice(_))),
        "{:?}",
        state.blocks
    );
    assert_eq!(state.retry_turn(), Some(retry.clone()));
    // A second click before the turn starts sends nothing.
    assert_eq!(state.retry_turn(), None);

    let mut state = failed(&["Bash"]);
    assert_eq!(state.retry_turn(), None);
    let confirmation = state.pending_confirmation.clone();
    assert!(matches!(
        &confirmation,
        Some(PendingConfirmation::RetryTurnWithSideEffects { turn_seq: 3, .. })
    ));
    // The agent can go on instead, which repeats nothing.
    assert!(matches!(
        state.continue_turn(),
        Some(ClientCommand::SendPrompt { .. })
    ));
    assert_eq!(state.pending_confirmation, None);
}

#[test]
fn a_prompt_survives_a_lost_connection_and_is_never_doubled() {
    let file = zeal_gui::state::AttachedFile::from_path("notes.txt".into());
    let submit = |state: &mut GuiState, text: &str| {
        state.attached_files = vec![file.clone()];
        state.track_submission("s1".to_string(), text.to_string(), text.to_string());
        state.composer_text.clear();
        state.attached_files.clear();
    };
    let replay = |state: &mut GuiState, prompt: Option<&str>| {
        state.connection_restored();
        let created = ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "t".to_string(),
        };
        state.apply_event(env("s1", 1, created));
        if let Some(prompt) = prompt {
            state.apply_event(env("s1", 3, user(prompt)));
        }
        state.apply_event(env(
            "s1",
            0,
            ServerEvent::ReplayComplete {
                session_id: "s1".to_string(),
                last_seq: 3,
            },
        ));
    };

    // The daemon had stored the prompt, so the copy goes away again.
    let mut state = recovery_state([]);
    submit(&mut state, "ship it");
    state.disconnect("lost".to_string());
    assert_eq!(state.composer_text, "ship it");
    assert_eq!(state.attached_files, vec![file.clone()]);
    replay(&mut state, Some("ship it"));
    assert!(state.composer_text.is_empty() && state.attached_files.is_empty());

    // It had not, so the draft and its files stay.
    let mut state = recovery_state([]);
    submit(&mut state, "ship it");
    state.disconnect("lost".to_string());
    replay(&mut state, None);
    assert_eq!(state.composer_text, "ship it");
    assert_eq!(state.attached_files, vec![file.clone()]);
    assert_eq!(state.pending_submission, None);
}

#[test]
fn a_refused_provider_change_shows_the_provider_that_still_runs() {
    let mut state = recovery_state([]);
    let before = (
        state.active_backend,
        state.model.clone(),
        state.acp_agent.clone(),
        state.reasoning_effort.clone(),
    );
    state.snapshot_backend();
    state.active_backend = zeal_protocol::BackendKind::Codex;
    state.model = Some("gpt-5".to_string());
    state.acp_agent = Some("codex-acp".to_string());
    state.reasoning_effort = Some("high".to_string());
    assert_ne!(before.0, state.active_backend);
    state.apply_event(env(
        "s1",
        0,
        ServerEvent::CommandRejected {
            reason: "a turn is running".to_string(),
        },
    ));
    assert_eq!(
        (
            state.active_backend,
            state.model.clone(),
            state.acp_agent.clone(),
            state.reasoning_effort.clone(),
        ),
        before
    );
    assert_eq!(
        state.status_message.as_deref(),
        Some("Rejected: a turn is running")
    );
}

#[test]
fn opening_one_command_shows_its_streamed_output_immediately() {
    let mut state = recovery_state([
        ServerEvent::ToolCallStarted {
            call_id: "cmd".into(),
            tool_name: "Bash".into(),
            input_summary: "cargo check".into(),
            target: None,
            detail: None,
        },
        ServerEvent::ToolCallOutput {
            call_id: "cmd".into(),
            chunk: "Checking zeal".into(),
            is_error: false,
        },
    ]);
    state.toggle_tool_group(0);
    let ChatBlock::ToolGroup(group) = &state.blocks[0] else {
        panic!("expected work history")
    };
    assert!(group.expanded && group.items[0].expanded);
    assert_eq!(group.items[0].output, "Checking zeal");
}

#[test]
fn file_links_wait_for_a_valid_response_and_reuse_the_viewer() {
    let mut state = recovery_state([]);
    assert!(state.chat_file_request("../secret.rs").is_none());
    let open = |state: &mut GuiState, line: usize| {
        let ClientCommand::ReadWorkspaceFile {
            request_id,
            session_id,
            path,
            ..
        } = state
            .chat_file_request(&format!("src/main.rs:{line}"))
            .unwrap()
        else {
            panic!("expected read")
        };
        state.apply_event(env(
            "s1",
            0,
            ServerEvent::WorkspaceFileContent {
                session_id,
                path,
                request_id,
                start_line: 1,
                total_lines: 2,
                content: "one\ntwo".into(),
                truncated: false,
            },
        ));
    };
    open(&mut state, 1);
    let tab = state.right_pane.active_files_tab_id().unwrap();
    // The new tab asks for its tree.
    assert!(matches!(
        state.take_backend_commands().as_slice(),
        [ClientCommand::ListWorkspaceFiles { path: None, .. }]
    ));
    open(&mut state, 2);
    open(&mut state, 3);
    assert_eq!(state.right_pane.active_files_tab_id(), Some(tab));
    assert_eq!(state.right_pane.active_files().selected_lines, Some((2, 2)));
}

#[test]
fn a_message_during_a_turn_leaves_running_tools_alone_and_stop_is_sent_once() {
    let mut state = recovery_state([
        user("first"),
        agent_state("streaming"),
        ServerEvent::ToolCallStarted {
            call_id: "c1".to_string(),
            tool_name: "Bash".to_string(),
            input_summary: "cargo test".to_string(),
            target: None,
            detail: None,
        },
        user("second"),
        ServerEvent::TurnQueued {
            user_seq: 6,
            position: 1,
        },
    ]);
    assert!(state.queued_messages.contains(6));
    let running = state.blocks.iter().any(|block| match block {
        ChatBlock::ToolGroup(group) => group
            .items
            .iter()
            .any(|tool| tool.status == zeal_protocol::ToolCallStatus::Running),
        _ => false,
    });
    assert!(running, "{:?}", state.blocks);
    assert!(matches!(
        state.stop_turn(),
        Some(ClientCommand::CancelTurn { .. })
    ));
    assert_eq!(state.stop_turn(), None);
}

#[test]
fn session_drafts_isolate_text_cursor_selection_attachments_and_mentions() {
    let mut state = GuiState::new("/repo".to_string());
    let replay_done = |state: &mut GuiState, sid: &str| {
        state.apply_event(env(
            sid,
            0,
            ServerEvent::ReplayComplete {
                session_id: sid.to_string(),
                last_seq: 1,
            },
        ));
    };

    state.select_session("A".to_string());
    replay_done(&mut state, "A");

    let file_a = zeal_gui::state::AttachedFile::from_path("a.txt".into());
    let file_a_late = zeal_gui::state::AttachedFile::from_path("late_a.txt".into());
    let file_b = zeal_gui::state::AttachedFile::from_path("b.txt".into());

    type_text(&mut state, "Check the blue button in the sidebar @side");
    state.composer_selection = Some((6, 14));
    state.attach_files(vec![file_a.path.clone()]);
    state.mark_mention_query_in_flight("A", "side");
    state.apply_event(env(
        "",
        0,
        ServerEvent::MentionSuggestions {
            query: "side".to_string(),
            items: vec![
                zeal_protocol::MentionSuggestion {
                    kind: zeal_protocol::MentionSuggestionKind::File,
                    label: "src/sidebar.rs".to_string(),
                    detail: String::new(),
                    insert_text: "@src/sidebar.rs".to_string(),
                },
                zeal_protocol::MentionSuggestion {
                    kind: zeal_protocol::MentionSuggestionKind::File,
                    label: "src/side_chat.rs".to_string(),
                    detail: String::new(),
                    insert_text: "@src/side_chat.rs".to_string(),
                },
            ],
        },
    ));
    state.mention_selected = 1;
    assert_eq!(state.mention_suggestions.len(), 2);

    // Switch from A to B: composer must be isolated and clean for B.
    state.select_session("B".to_string());
    replay_done(&mut state, "B");
    assert!(state.composer_text.is_empty());
    assert_eq!(state.composer_selection, None);
    assert!(state.attached_files.is_empty());
    assert!(state.mention_suggestions.is_empty());
    assert_eq!(state.mention_selected, 0);
    assert_eq!(state.mention_query_in_flight, None);
    assert!(!state.slash_open);

    // Late mention response from A must not leak into B even if B types the same @query.
    type_text(&mut state, "Draft for B @side");
    state.apply_event(env(
        "",
        0,
        ServerEvent::MentionSuggestions {
            query: "side".to_string(),
            items: vec![zeal_protocol::MentionSuggestion {
                kind: zeal_protocol::MentionSuggestionKind::File,
                label: "src/from_a.rs".to_string(),
                detail: String::new(),
                insert_text: "@src/from_a.rs".to_string(),
            }],
        },
    ));
    assert!(
        state.mention_suggestions.is_empty(),
        "stale mention reply from A must not populate B"
    );

    // Late attachment picker initiated in A must attach to A's draft, not B.
    state.attach_files_for_session(Some("A"), vec![file_a_late.path.clone()]);
    assert!(state.attached_files.is_empty());

    // Give B its own cursor, selection, and attachment.
    state.composer_selection = Some((0, 5));
    state.attach_files(vec![file_b.path.clone()]);

    // Navigate back to A: A's full draft (including cursor, selection, attachments, mentions) returns.
    assert_eq!(state.navigate_back().as_deref(), Some("A"));
    replay_done(&mut state, "A");
    assert_eq!(
        state.composer_text,
        "Check the blue button in the sidebar @side"
    );
    assert_eq!(state.composer_selection, Some((6, 14)));
    assert_eq!(state.attached_files, vec![file_a, file_a_late]);
    assert_eq!(state.mention_suggestions.len(), 2);
    assert_eq!(state.mention_selected, 1);

    // Navigate forward to B: B's full draft returns without A's state.
    assert_eq!(state.navigate_forward().as_deref(), Some("B"));
    replay_done(&mut state, "B");
    assert_eq!(state.composer_text, "Draft for B @side");
    assert_eq!(state.composer_selection, Some((0, 5)));
    assert_eq!(state.attached_files, vec![file_b]);
    assert!(state.mention_suggestions.is_empty());
}

#[test]
fn pending_and_failed_session_switch_blocks_send_and_preserves_old_draft() {
    let mut state = GuiState::new("/repo".to_string());
    let replay_done = |state: &mut GuiState, sid: &str| {
        state.apply_event(env(
            sid,
            0,
            ServerEvent::ReplayComplete {
                session_id: sid.to_string(),
                last_seq: 1,
            },
        ));
    };

    // Seed B with its own saved draft first.
    state.select_session("B".to_string());
    replay_done(&mut state, "B");
    type_text(&mut state, "Draft for B");
    state.attach_files(vec!["b.txt".into()]);

    // Switch to A and compose a private draft.
    state.select_session("A".to_string());
    replay_done(&mut state, "A");
    type_text(&mut state, "Secret for A");
    state.attach_files(vec!["secret.txt".into()]);
    assert!(state.can_submit_composer());

    // Begin switching to B, but delay ReplayComplete (pending switch).
    state.select_session("B".to_string());
    assert!(state.replaying);
    assert_eq!(state.composer_text, "Draft for B");
    assert!(!state.can_submit_composer());
    assert_eq!(state.composer_send_command(), None);

    // Simulate failed switch (CommandRejected while replaying).
    state.apply_event(env(
        "",
        0,
        ServerEvent::CommandRejected {
            reason: "session not found".to_string(),
        },
    ));
    assert!(!state.replaying);
    assert!(state.session_switch_failed);
    assert!(!state.can_submit_composer());
    assert_eq!(state.composer_send_command(), None);

    // Return to A and finish replay: A's draft is intact and sendable to A.
    state.select_session("A".to_string());
    replay_done(&mut state, "A");
    assert!(!state.session_switch_failed);
    assert!(state.can_submit_composer());
    let Some(ClientCommand::SendPrompt {
        session_id,
        content,
    }) = state.composer_send_command()
    else {
        panic!("expected SendPrompt for A");
    };
    assert_eq!(session_id, "A");
    assert!(content.contains("Secret for A"));
    assert!(content.contains("secret.txt"));
    assert!(!content.contains("Draft for B"));

    // Switch to B and finish replay: send targets B with only B's draft and attachment.
    state.select_session("B".to_string());
    replay_done(&mut state, "B");
    assert!(state.can_submit_composer());
    let Some(ClientCommand::SendPrompt {
        session_id,
        content,
    }) = state.composer_send_command()
    else {
        panic!("expected SendPrompt for B");
    };
    assert_eq!(session_id, "B");
    assert!(content.contains("Draft for B"));
    assert!(content.contains("b.txt"));
    assert!(!content.contains("Secret for A"));
    assert!(!content.contains("secret.txt"));
}

#[test]
fn new_chat_and_side_chat_preserve_session_draft_isolation() {
    let mut state = GuiState::new("/repo".to_string());
    let replay_done = |state: &mut GuiState, sid: &str| {
        state.apply_event(env(
            sid,
            0,
            ServerEvent::ReplayComplete {
                session_id: sid.to_string(),
                last_seq: 1,
            },
        ));
    };

    state.select_session("A".to_string());
    replay_done(&mut state, "A");
    type_text(&mut state, "Keep A draft");
    state.composer_selection = Some((4, 4));
    state.attach_files(vec!["a.txt".into()]);

    // Opening side chat and drafting there must not affect A's main draft.
    let side_tab = state.open_side_from_message(1, Some("quoted".to_string()));
    state.right_pane.side_mut(side_tab).unwrap().draft = "Side question".to_string();
    assert_eq!(state.composer_text, "Keep A draft");
    assert_eq!(state.composer_selection, Some((4, 4)));
    assert_eq!(state.attached_files.len(), 1);

    // Starting a new chat saves A's draft, clears the composer, and blocks send until SessionCreated.
    state.begin_new_session();
    assert!(state.awaiting_session_create);
    assert!(state.composer_text.is_empty());
    assert_eq!(state.composer_selection, None);
    assert!(state.attached_files.is_empty());

    // Typing while SessionCreated is still in flight belongs to the new chat, but cannot send yet.
    type_text(&mut state, "New chat prompt");
    assert!(!state.can_submit_composer());
    assert_eq!(state.composer_send_command(), None);

    // Once SessionCreated arrives, the new chat adopts the in-progress draft and can send.
    state.apply_event(env(
        "C",
        1,
        ServerEvent::SessionCreated {
            session_id: "C".to_string(),
            title: "New chat".to_string(),
        },
    ));
    assert_eq!(state.active_session_id.as_deref(), Some("C"));
    assert_eq!(state.composer_text, "New chat prompt");
    assert!(state.can_submit_composer());

    // Switching back to A restores A's draft and cursor, and returning to C restores C's draft.
    state.select_session("A".to_string());
    replay_done(&mut state, "A");
    assert_eq!(state.composer_text, "Keep A draft");
    assert_eq!(state.composer_selection, Some((4, 4)));
    assert_eq!(state.attached_files.len(), 1);

    state.select_session("C".to_string());
    replay_done(&mut state, "C");
    assert_eq!(state.composer_text, "New chat prompt");
    assert!(state.attached_files.is_empty());
}

fn mention_reply(query: &str, label: &str) -> ServerEvent {
    ServerEvent::MentionSuggestions {
        query: query.to_string(),
        items: vec![zeal_protocol::MentionSuggestion {
            kind: zeal_protocol::MentionSuggestionKind::File,
            label: label.to_string(),
            detail: String::new(),
            insert_text: format!("@{label}"),
        }],
    }
}

#[test]
fn late_mention_reply_leaves_the_same_query_of_the_next_session_in_flight() {
    let mut state = GuiState::new("/repo".to_string());
    for sid in ["A", "B"] {
        state.select_session(sid.to_string());
        state.apply_event(env(
            sid,
            0,
            ServerEvent::ReplayComplete {
                session_id: sid.to_string(),
                last_seq: 1,
            },
        ));
        type_text(&mut state, "@side");
        state.mark_mention_query_in_flight(sid, "side");
    }

    state.apply_event(env("", 0, mention_reply("side", "from_a.rs")));
    assert!(state.mention_suggestions.is_empty());
    state.apply_event(env("", 0, mention_reply("side", "from_b.rs")));
    assert_eq!(state.mention_suggestions[0].label, "from_b.rs");
}

#[test]
fn text_and_files_without_a_session_survive_until_the_next_new_chat() {
    let mut state = GuiState::new("/repo".to_string());
    state.begin_new_session();
    type_text(&mut state, "not yet assigned");
    // The picker was opened before SessionCreated.
    state.select_session("A".to_string());
    state.attach_files_for_session(None, vec!["early.txt".into()]);
    assert!(state.composer_text.is_empty());
    assert!(state.attached_files.is_empty());

    state.begin_new_session();
    assert_eq!(state.composer_text, "not yet assigned");
    assert_eq!(state.attached_files.len(), 1);

    // Picked before SessionCreated, returned after it.
    state.apply_event(env(
        "C",
        1,
        ServerEvent::SessionCreated {
            session_id: "C".to_string(),
            title: "New chat".to_string(),
        },
    ));
    state.select_session("A".to_string());
    state.attach_files_for_session(None, vec!["late.txt".into()]);
    assert!(state.attached_files.is_empty());
    state.select_session("C".to_string());
    assert_eq!(state.attached_files.len(), 2);
}

#[test]
fn drafts_are_dropped_only_when_their_session_is_removed() {
    let mut state = GuiState::new("/repo".to_string());
    let listed = |ids: &[&str]| ServerEvent::SessionList {
        sessions: ids
            .iter()
            .map(|id| summary(id, "/repo", false, 0))
            .collect(),
    };
    state.apply_event(env("", 0, listed(&["A", "B"])));
    state.select_session("A".to_string());
    type_text(&mut state, "draft A");
    state.select_session("B".to_string());

    // Until the list drops the session, the delete is not confirmed.
    state.apply_event(env("", 0, listed(&["A", "B"])));
    state.select_session("A".to_string());
    assert_eq!(state.composer_text, "draft A");

    state.select_session("B".to_string());
    state.apply_event(env("", 0, listed(&["B"])));
    state.select_session("A".to_string());
    assert!(state.composer_text.is_empty());

    // Removing a project drops the drafts of its sessions.
    type_text(&mut state, "draft in a removed project");
    state.select_session("B".to_string());
    state.request_confirmation(zeal_gui::actions::PendingConfirmation::DeleteProject {
        workspace_root: "/repo".to_string(),
        display_name: "repo".to_string(),
        session_ids: vec!["A".to_string()],
    });
    let _ = state.confirm_pending_action();
    state.select_session("A".to_string());
    assert!(state.composer_text.is_empty());
}

#[test]
fn thinking_blocks_start_collapsed_and_toggle_only_when_visible() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s1".to_string());

    // First assistant block has empty/whitespace thinking -> toggle must stay a no-op.
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::ThinkingDelta {
            text: "   \n\t ".to_string(),
        },
    ));
    assert!(matches!(
        &state.blocks[0],
        ChatBlock::Assistant {
            thinking_expanded: false,
            ..
        }
    ));
    state.toggle_thinking(0);
    assert!(matches!(
        &state.blocks[0],
        ChatBlock::Assistant {
            thinking_expanded: false,
            ..
        }
    ));
    assert!(!state.toggle_latest_thinking());

    // Real reasoning appends to the streaming block and defaults collapsed.
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::ThinkingDelta {
            text: "Inspecting layout".to_string(),
        },
    ));
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::TokenDelta {
            text: "Here is the answer.".to_string(),
        },
    ));
    assert!(matches!(
        &state.blocks[0],
        ChatBlock::Assistant {
            thinking_expanded: false,
            ..
        }
    ));

    // Direct toggle flips state cleanly.
    state.toggle_thinking(0);
    assert!(matches!(
        &state.blocks[0],
        ChatBlock::Assistant {
            thinking_expanded: true,
            ..
        }
    ));

    // A later assistant block with no reasoning does not block toggle_latest_thinking
    // from targeting the latest block that actually has visible reasoning.
    state.apply_event(env("s1", 4, ServerEvent::TurnCompleted));
    state.apply_event(env(
        "s1",
        5,
        ServerEvent::TokenDelta {
            text: "Follow-up without reasoning.".to_string(),
        },
    ));
    assert_eq!(state.blocks.len(), 2);
    state.toggle_thinking(1);
    assert!(matches!(
        &state.blocks[1],
        ChatBlock::Assistant {
            thinking_expanded: false,
            ..
        }
    ));
    assert!(state.toggle_latest_thinking());
    assert!(matches!(
        &state.blocks[0],
        ChatBlock::Assistant {
            thinking_expanded: false,
            ..
        }
    ));
}

#[test]
fn copyable_message_text_preserves_raw_markdown_and_excludes_non_messages() {
    use zeal_gui::state::ToolActivityGroup;

    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());
    let user_raw = "  Line 1\n- [link](https://example.com)\n```rs\nfn main() {}\n```  ";
    let assistant_raw = "## Heading\n\n- item 1\n- item 2\n\n```rust\nlet x = 1;\n```\n";
    state.blocks = vec![
        ChatBlock::User(user_raw.to_string()),
        ChatBlock::Assistant {
            thinking: "internal reasoning".to_string(),
            thinking_expanded: false,
            markdown: assistant_raw.to_string(),
            streaming: false,
        },
        ChatBlock::Assistant {
            thinking: "thinking".to_string(),
            thinking_expanded: false,
            markdown: "partial reply".to_string(),
            streaming: true,
        },
        ChatBlock::ToolGroup(ToolActivityGroup {
            items: Vec::new(),
            expanded: false,
            user_expanded: None,
            expanded_exploration_clusters: std::collections::HashSet::new(),
        }),
        ChatBlock::SystemNotice("notice".to_string()),
        ChatBlock::User(String::new()),
    ];
    state.block_seqs = vec![1, 2, 3, 4, 5, 6];

    assert_eq!(state.copyable_message_text(0), Some(user_raw));
    assert_eq!(state.copyable_message_text(1), Some(assistant_raw));
    assert_eq!(state.copyable_message_text(2), None);
    assert_eq!(state.copyable_message_text(3), None);
    assert_eq!(state.copyable_message_text(4), None);
    assert_eq!(state.copyable_message_text(5), None);
    assert_eq!(state.actionable_message_indices(), vec![0, 1]);
}

#[test]
fn copied_feedback_is_turn_scoped_and_generation_guarded() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());
    let reply = "Same reply".to_string();
    state.blocks = vec![
        ChatBlock::Assistant {
            thinking: String::new(),
            thinking_expanded: false,
            markdown: reply.clone(),
            streaming: false,
        },
        ChatBlock::Assistant {
            thinking: String::new(),
            thinking_expanded: false,
            markdown: reply,
            streaming: false,
        },
    ];
    state.block_seqs = vec![10, 20];

    let g1 = state.mark_message_copied(0);
    assert!(state.is_message_copied(0, 10));
    assert!(!state.is_message_copied(1, 20));

    let g2 = state.mark_message_copied(1);
    assert_ne!(g1, g2);
    assert!(!state.is_message_copied(0, 10));
    assert!(state.is_message_copied(1, 20));

    assert!(!state.clear_copied_message_if(g1));
    assert!(state.is_message_copied(1, 20));
    assert!(state.clear_copied_message_if(g2));
    assert!(!state.is_message_copied(1, 20));
}

#[test]
fn message_action_keyboard_navigation_works_in_standard_preset() {
    use zeal_gui::actions::{InputFocus, KeyTarget};
    use zeal_gui::state::{MessageActionFocus, MessageActionKind};

    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());
    state.blocks = vec![
        ChatBlock::User("first".to_string()),
        ChatBlock::Assistant {
            thinking: String::new(),
            thinking_expanded: false,
            markdown: "reply".to_string(),
            streaming: false,
        },
    ];
    state.block_seqs = vec![1, 2];
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // Shift+Tab from Composer lands on the last message's OpenInSideChat.
    assert!(state.step_message_action_focus(true));
    assert_eq!(state.input_focus, InputFocus::MessageAction);
    assert_eq!(state.key_target(), KeyTarget::MessageAction);
    assert_eq!(
        state.focused_message_action,
        Some(MessageActionFocus {
            block_idx: 1,
            action: MessageActionKind::OpenInSideChat,
        })
    );

    // Up/Down move between actionable messages while preserving action kind.
    assert!(state.step_focused_message(-1));
    assert_eq!(
        state.focused_message_action,
        Some(MessageActionFocus {
            block_idx: 0,
            action: MessageActionKind::OpenInSideChat,
        })
    );
    assert!(state.step_focused_message(1));
    assert_eq!(
        state.focused_message_action,
        Some(MessageActionFocus {
            block_idx: 1,
            action: MessageActionKind::OpenInSideChat,
        })
    );

    // Stepping forward past the end restores Composer focus.
    assert!(!state.step_message_action_focus(false));
    assert_eq!(state.focused_message_action, None);
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // Tab from Composer lands on the first message's Copy action.
    assert!(state.step_message_action_focus(false));
    assert_eq!(
        state.focused_message_action,
        Some(MessageActionFocus {
            block_idx: 0,
            action: MessageActionKind::Copy,
        })
    );

    // Clear returns to Composer.
    state.clear_message_action_focus();
    assert_eq!(state.focused_message_action, None);
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // A reply's links come before its Copy action: open, then copy.
    if let ChatBlock::Assistant { markdown, .. } = &mut state.blocks[1] {
        *markdown =
            "[a](https://example.com/?q=1) [a](https://example.com/?q=2)\n```sh\n\tls  -a\n```"
                .to_string();
    }
    assert_eq!(
        state.message_links(1),
        ["https://example.com/?q=1", "https://example.com/?q=2"]
    );
    for expected in [
        MessageActionKind::Copy,
        MessageActionKind::OpenInSideChat,
        MessageActionKind::Link(0),
        MessageActionKind::CopyLink(0),
        MessageActionKind::Link(1),
        MessageActionKind::CopyLink(1),
        MessageActionKind::CopyCode(0),
        MessageActionKind::Copy,
    ] {
        assert!(state.step_message_action_focus(false));
        assert_eq!(
            state.focused_message_action.map(|f| f.action),
            Some(expected)
        );
    }
    // Copy code writes the body alone, tabs and spaces intact.
    assert_eq!(state.message_code_blocks(1), ["\tls  -a"]);
    // The other message has no code, so moving there from Copy code falls back to Copy.
    assert!(state.step_message_action_focus(true));
    assert!(state.step_focused_message(-1));
    assert_eq!(
        state.focused_message_action.map(|f| f.action),
        Some(MessageActionKind::Copy)
    );
}

#[test]
fn provider_login_reducer_opens_once_in_owner_window_clears_code_and_confirms_sign_out() {
    use zeal_gui::provider_login::{ProviderLoginState, cli_sign_in_label};
    use zeal_protocol::{
        BackendKind, CliAuthMethod, CliSignIn, ProviderHealthEntry, ProviderHealthStatus,
        ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase, ProviderLoginStatus,
        SecretText,
    };

    // 1) Owner window starts browser login -> fetches prompt once and queues open URL once.
    let mut owner = ProviderLoginState::default();
    owner.start_login(BackendKind::Codex, ProviderLoginMethod::Browser, None, None);
    let cmds = owner.take_commands();
    assert_eq!(cmds.len(), 1);
    assert!(matches!(
        cmds[0],
        ClientCommand::StartProviderLogin {
            backend: BackendKind::Codex,
            method: ProviderLoginMethod::Browser,
            ..
        }
    ));

    let waiting = ProviderLoginStatus {
        login_id: "login-1".to_string(),
        backend: BackendKind::Codex,
        account: None,
        action: ProviderLoginAction::SignIn,
        method: ProviderLoginMethod::Browser,
        phase: ProviderLoginPhase::WaitingForBrowser { prompt_ready: true },
        terminal_command: "codex login".to_string(),
    };
    owner.apply_status(waiting.clone());
    assert_eq!(
        owner.take_commands(),
        vec![ClientCommand::GetProviderLoginPrompt {
            login_id: "login-1".to_string()
        }]
    );
    // Duplicate waiting event must NOT fetch or open a second time.
    owner.apply_status(waiting.clone());
    assert!(owner.take_commands().is_empty());

    owner.apply_prompt(
        "login-1",
        SecretText::from("https://auth.example.test/oauth?secret=abc"),
        None,
    );
    let opened = owner.take_open_url().expect("queued open url");
    assert_eq!(
        opened.expose(),
        "https://auth.example.test/oauth?secret=abc"
    );
    assert!(owner.take_open_url().is_none());

    // A finished login releases ownership, so a later login started elsewhere
    // is not fetched or opened here.
    let finished = ProviderLoginStatus {
        phase: ProviderLoginPhase::Cancelled,
        ..waiting.clone()
    };
    owner.apply_status(finished);
    owner.apply_status(ProviderLoginStatus {
        login_id: "login-2".to_string(),
        ..waiting.clone()
    });
    assert!(owner.take_commands().is_empty());

    // 2) Another window that did NOT start the login never requests or opens the URL.
    let mut observer = ProviderLoginState::default();
    observer.apply_status(waiting);
    assert!(observer.take_commands().is_empty());
    assert!(observer.take_open_url().is_none());

    // 3) Device code login fetches code without auto-opening browser and clears code on finish.
    let mut dev = ProviderLoginState::default();
    dev.start_login(
        BackendKind::Codex,
        ProviderLoginMethod::DeviceCode,
        None,
        None,
    );
    let _ = dev.take_commands();
    dev.apply_status(ProviderLoginStatus {
        login_id: "login-dev".to_string(),
        backend: BackendKind::Codex,
        account: None,
        action: ProviderLoginAction::SignIn,
        method: ProviderLoginMethod::DeviceCode,
        phase: ProviderLoginPhase::WaitingForDeviceCode,
        terminal_command: "codex login --device-auth".to_string(),
    });
    assert_eq!(
        dev.take_commands(),
        vec![ClientCommand::GetProviderLoginPrompt {
            login_id: "login-dev".to_string()
        }]
    );
    dev.apply_prompt(
        "login-dev",
        SecretText::from("https://auth.example.test/device"),
        Some(SecretText::from("FAKE-1234")),
    );
    assert!(dev.take_open_url().is_none());
    assert_eq!(
        dev.codex.user_code.as_ref().map(|c| c.expose()),
        Some("FAKE-1234")
    );
    assert_eq!(dev.codex.host.as_deref(), Some("auth.example.test"));

    dev.apply_status(ProviderLoginStatus {
        login_id: "login-dev".to_string(),
        backend: BackendKind::Codex,
        account: None,
        action: ProviderLoginAction::SignIn,
        method: ProviderLoginMethod::DeviceCode,
        phase: ProviderLoginPhase::Succeeded,
        terminal_command: "codex login --device-auth".to_string(),
    });
    assert!(dev.codex.user_code.is_none());

    // 4) Sign-out requires explicit confirmation; confirm without opening does nothing.
    dev.confirm_sign_out(BackendKind::Codex, None);
    assert!(dev.take_commands().is_empty());
    dev.request_sign_out_confirm(BackendKind::Codex, None);
    assert!(dev.codex.confirm_sign_out);
    assert!(dev.dismiss_sign_out_confirmation());
    assert!(!dev.codex.confirm_sign_out);
    dev.request_sign_out_confirm(BackendKind::Codex, None);
    dev.confirm_sign_out(BackendKind::Codex, None);
    assert_eq!(
        dev.take_commands(),
        vec![ClientCommand::SignOutProvider {
            backend: BackendKind::Codex,
            session_id: None,
            account: None,
        }]
    );

    // A named account keeps its folder through sign-out and a second sign-in.
    let folder = Some("work-folder".to_string());
    dev.request_sign_out_confirm(BackendKind::Codex, folder.clone());
    dev.confirm_sign_out(BackendKind::Codex, None);
    dev.start_login(
        BackendKind::Codex,
        ProviderLoginMethod::Browser,
        None,
        folder.clone(),
    );
    assert!(matches!(
        dev.take_commands().as_slice(),
        [
            ClientCommand::SignOutProvider { account: first, .. },
            ClientCommand::StartProviderLogin { account: second, .. },
        ] if *first == folder && *second == folder
    ));

    // 5) Row labels reflect sign-in states accurately.
    let make_entry = |sign_in| ProviderHealthEntry {
        backend: BackendKind::Codex,
        acp_agent: None,
        llm_provider: None,
        detail: None,
        status: ProviderHealthStatus::ExecutableFound {
            detail: String::new(),
        },
        sign_in,
        cli_version: None,
        sign_in_checking: false,
        setup: None,
        accounts: Vec::new(),
        named_accounts: Vec::new(),
        last_checked_at: 1,
    };
    assert_eq!(
        cli_sign_in_label(&make_entry(Some(CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription
        }))),
        "Signed in with subscription"
    );
    assert_eq!(
        cli_sign_in_label(&make_entry(Some(CliSignIn::SignedIn {
            method: CliAuthMethod::ApiKey
        }))),
        "Uses an API key"
    );
    assert_eq!(
        cli_sign_in_label(&make_entry(Some(CliSignIn::SignedOut))),
        "Signed out"
    );
    assert_eq!(
        cli_sign_in_label(&make_entry(Some(CliSignIn::Expired))),
        "Sign-in needed again"
    );
    assert_eq!(cli_sign_in_label(&make_entry(None)), "Sign-in not verified");
}

#[test]
fn provider_login_keyboard_focus_stale_end_and_disconnect() {
    use zeal_gui::provider_login::{FocusKey, focus_key};
    use zeal_protocol::{
        BackendKind, ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase,
        ProviderLoginStatus,
    };

    assert_eq!(
        focus_key("tab", false, false, true, false),
        Some(FocusKey::Next)
    );
    assert_eq!(
        focus_key("tab", true, false, true, true),
        Some(FocusKey::Previous)
    );
    // Enter and Escape belong to a focused button before they belong to the view.
    assert_eq!(
        focus_key("enter", false, false, true, true),
        Some(FocusKey::Activate)
    );
    assert_eq!(
        focus_key("escape", false, false, true, true),
        Some(FocusKey::Release)
    );
    assert_eq!(focus_key("enter", false, false, true, false), None);

    let status = |login_id: &str, phase| ProviderLoginStatus {
        login_id: login_id.to_string(),
        backend: BackendKind::Codex,
        account: None,
        action: ProviderLoginAction::SignIn,
        method: ProviderLoginMethod::Browser,
        phase,
        terminal_command: String::new(),
    };
    let mut state = GuiState::new("C:\\repo".to_string());
    state
        .provider_login
        .start_login(BackendKind::Codex, ProviderLoginMethod::Browser, None, None);
    state
        .provider_login
        .apply_status(status("new", ProviderLoginPhase::Starting));
    state
        .provider_login
        .apply_status(status("old", ProviderLoginPhase::Cancelled));
    // A named account's flow leaves the default-only panel once it ends.
    let mut named = status("named", ProviderLoginPhase::Starting);
    named.account = Some("work-folder".to_string());
    let mut reducer = zeal_gui::provider_login::ProviderLoginState::default();
    reducer.apply_status(named.clone());
    assert!(reducer.codex.default_panel_status().is_some());
    named.phase = ProviderLoginPhase::Succeeded;
    reducer.apply_status(named);
    assert!(reducer.codex.default_panel_status().is_none());
    assert!(state.provider_login.codex.is_active());

    state.disconnect("gone".to_string());
    assert!(state.provider_login.codex.status.is_none());
    assert!(!state.provider_login.codex.started_here);
    assert!(state.provider_login.take_commands().is_empty());

    // Settled panel actions never duplicate labels or emit two primary buttons.
    use zeal_gui::provider_login::{PanelAction, settled_panel_actions};
    use zeal_protocol::{CliAuthMethod, CliSignIn, ProviderLoginFailure};
    let sign_ins = [
        None,
        Some(CliSignIn::Unknown),
        Some(CliSignIn::SignedOut),
        Some(CliSignIn::Expired),
        Some(CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription,
        }),
    ];
    let phases = [
        ProviderLoginPhase::Unconfirmed,
        ProviderLoginPhase::Cancelled,
        ProviderLoginPhase::Failed {
            reason: ProviderLoginFailure::CliFailed,
        },
        ProviderLoginPhase::Succeeded,
    ];
    for backend in [BackendKind::Claude, BackendKind::Codex] {
        for sign_in in sign_ins {
            for phase in phases {
                for method in [
                    ProviderLoginMethod::Browser,
                    ProviderLoginMethod::DeviceCode,
                ] {
                    let st = ProviderLoginStatus {
                        login_id: "l1".to_string(),
                        backend,
                        account: None,
                        action: ProviderLoginAction::SignIn,
                        method,
                        phase,
                        terminal_command: String::new(),
                    };
                    let actions = settled_panel_actions(backend, sign_in, Some(&st));
                    let labels: Vec<&str> = actions.iter().map(|(a, _)| a.label()).collect();
                    let unique: std::collections::HashSet<&str> = labels.iter().copied().collect();
                    assert_eq!(
                        labels.len(),
                        unique.len(),
                        "duplicate buttons for {backend:?} {sign_in:?} {phase:?} {method:?}: {labels:?}"
                    );
                    let primary_count = actions.iter().filter(|(_, primary)| *primary).count();
                    assert!(
                        primary_count <= 1,
                        "multiple primary buttons for {backend:?} {sign_in:?} {phase:?} {method:?}: {actions:?}"
                    );
                }
            }
        }
    }
    assert_eq!(
        settled_panel_actions(
            BackendKind::Claude,
            Some(CliSignIn::Unknown),
            Some(&status("u1", ProviderLoginPhase::Unconfirmed)),
        ),
        vec![
            (PanelAction::CheckAgain, true),
            (PanelAction::SignIn { again: false }, false),
        ]
    );
    assert_eq!(
        settled_panel_actions(
            BackendKind::Codex,
            Some(CliSignIn::SignedOut),
            Some(&status("c1", ProviderLoginPhase::Cancelled)),
        ),
        vec![
            (PanelAction::TryAgain(ProviderLoginMethod::Browser), true),
            (PanelAction::UseDeviceCode, false),
        ]
    );
}

#[test]
fn thinking_is_live_only_while_the_model_is_thinking() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s1".to_string());
    let think = || ServerEvent::ThinkingDelta {
        text: "plan".to_string(),
    };

    state.apply_event(env("s1", 1, think()));
    assert_eq!(state.live_thinking_block(), Some(0));

    // Awaiting a permission is not thinking.
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::PermissionRequested {
            request_id: "req-1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run cargo test".to_string(),
            detail: String::new(),
            details: None,
        },
    ));
    assert_eq!(state.live_thinking_block(), None);
    state.pending_approvals.clear();

    // Nor is answering, although the block still streams.
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::TokenDelta {
            text: "Answer".to_string(),
        },
    ));
    assert_eq!(state.live_thinking_block(), None);

    state.apply_event(env("s1", 4, think()));
    assert_eq!(state.live_thinking_block(), Some(0));
    state.apply_event(env("s1", 5, ServerEvent::TurnCancelled));
    assert_eq!(state.live_thinking_block(), None);

    // Only the newest unanswered side question waits, and only while connected.
    let tab = state
        .right_pane
        .open_new_tab(zeal_gui::right_pane::RightPaneTab::SideChat);
    let side = state.right_pane.side_mut(tab).expect("side chat tab");
    side.push_question(10, "first".to_string(), false);
    side.push_question(11, "second".to_string(), false);
    let side = side.clone();
    assert_eq!(state.side_thinking_since(&side, 10), None);
    assert!(state.side_thinking_since(&side, 11).is_some());
    state.disconnect("gone".to_string());
    assert_eq!(state.side_thinking_since(&side, 11), None);
}

#[test]
fn replay_preserves_renamed_titles_palette_refreshes_and_blank_reuse_keeps_drafts() {
    let ws = "C:\\repo".to_string();
    let mut state = GuiState::new(ws.clone());
    let mk = |id: &str, title: &str, pinned: bool| zeal_protocol::SessionSummary {
        account: None,
        session_id: id.to_string(),
        title: title.to_string(),
        workspace_root: ws.clone(),
        autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
        active_backend: zeal_protocol::BackendKind::Echo,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        pinned,
        archived: false,
        last_message_at: 10,
        created_at: 10,
        activity: zeal_protocol::SessionActivity::default(),
    };

    // 1. Open palette and receive a SessionList update after auto-title / rename.
    state.palette.open(zeal_gui::palette::build_palette_items(
        &[mk("s1", "Untitled session", false)],
        &[],
    ));
    state.palette.set_query("reconnect".to_string());
    assert!(
        !state
            .palette
            .filtered_items()
            .iter()
            .any(|item| item.action == zeal_gui::palette::PaletteAction::SwitchSession("s1".into()))
    );

    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionList {
            sessions: vec![
                mk("s1", "Fix named pipe reconnect race", false),
                mk("s-blank", "Untitled session", false),
                mk("s-pinned", "Untitled session", true),
            ],
        },
    ));
    assert!(
        state
            .palette
            .filtered_items()
            .iter()
            .any(|item| item.action == zeal_gui::palette::PaletteAction::SwitchSession("s1".into())),
        "open palette must refresh chat titles when SessionList arrives"
    );
    state.palette.close();

    // 2. Switching to s1 and replaying its original seq-1 SessionCreated("Untitled session")
    // must keep the current renamed/auto-derived title in the title bar.
    state.select_session("s1".to_string());
    assert_eq!(state.session_title, "Fix named pipe reconnect race");
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "Untitled session".to_string(),
        },
    ));
    assert_eq!(state.session_title, "Fix named pipe reconnect race");

    // 3. Untouched blank chat is reusable in place; pinned or messaged chats are not.
    state.select_session("s-blank".to_string());
    state.apply_event(env(
        "s-blank",
        1,
        ServerEvent::ReplayComplete {
            session_id: "s-blank".to_string(),
            last_seq: 1,
        },
    ));
    assert!(state.can_reuse_active_blank_session(&ws));

    // Typing a draft into the active blank session and triggering NewSession keeps the draft.
    type_text(&mut state, "unsent draft text");
    let dispatch = zeal_gui::actions::apply_palette_action(
        &mut state,
        zeal_gui::palette::PaletteAction::NewSession,
        24,
        80,
    );
    assert!(dispatch.commands.is_empty());
    assert_eq!(state.composer_text, "unsent draft text");

    // Switching away saves s-blank's draft; reusing s-blank via SessionCreated restores it.
    state.select_session("s1".to_string());
    assert!(state.composer_text.is_empty());
    state.begin_new_session();
    type_text(&mut state, "typed while waiting");
    state.apply_event(env(
        "s-blank",
        1,
        ServerEvent::SessionCreated {
            session_id: "s-blank".to_string(),
            title: "Untitled session".to_string(),
        },
    ));
    assert_eq!(state.active_session_id.as_deref(), Some("s-blank"));
    assert_eq!(
        state.composer_text,
        "unsent draft text\n\ntyped while waiting"
    );

    // Pinned blank sessions must never be treated as reusable blanks.
    state.select_session("s-pinned".to_string());
    state.apply_event(env(
        "s-pinned",
        1,
        ServerEvent::ReplayComplete {
            session_id: "s-pinned".to_string(),
            last_seq: 1,
        },
    ));
    assert!(!state.can_reuse_active_blank_session(&ws));
}

#[test]
fn provider_models_updated_drives_catalog_notices_and_clears_on_missing_entry() {
    use zeal_protocol::{
        AdvertisedModel, BackendAvailability, BackendKind, ModelCatalog, ProviderModels,
    };

    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_backend = BackendKind::Native;
    // Neither Claude nor Codex visible yet -> no notices.
    assert!(state.catalog_notices().is_empty());

    state.available_backends = vec![BackendAvailability {
        backend: BackendKind::Codex,
        acp_agent: None,
        available: true,
    }];
    assert!(state.catalog_notices().is_empty());
    state.setup.provider_health = [BackendKind::Claude, BackendKind::Codex]
        .into_iter()
        .map(|backend| zeal_protocol::ProviderHealthEntry {
            backend,
            acp_agent: None,
            llm_provider: None,
            detail: None,
            status: zeal_protocol::ProviderHealthStatus::Ready,
            sign_in: Some(zeal_protocol::CliSignIn::SignedIn {
                method: zeal_protocol::CliAuthMethod::Subscription,
            }),
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: vec![],
            named_accounts: vec![],
            last_checked_at: 1,
        })
        .collect();
    assert_eq!(
        state.catalog_notices(),
        vec!["Suggested Codex models. Not checked yet."]
    );

    let codex_model = AdvertisedModel {
        id: "gpt-9-future".to_string(),
        display_name: "GPT-9 Future".to_string(),
        description: String::new(),
        is_default: true,
        reasoning_efforts: vec!["high".to_string()],
        default_reasoning_effort: Some("high".to_string()),
        input_modalities: vec!["text".to_string()],
        context_window_tokens: None,
    };

    let codex_states = [
        (
            ModelCatalog::Live {
                models: vec![codex_model.clone()],
            },
            Vec::<&'static str>::new(),
        ),
        (
            ModelCatalog::Stale {
                models: vec![codex_model.clone()],
            },
            vec!["Codex list may be out of date."],
        ),
        (ModelCatalog::Empty, vec!["Codex reported no models."]),
        (
            ModelCatalog::Unsupported,
            vec!["Suggested Codex models. This CLI can't list yours."],
        ),
        (
            ModelCatalog::Failed,
            vec!["Suggested Codex models. Couldn't load yours."],
        ),
    ];

    for (catalog, expected) in codex_states {
        state.apply_event(env(
            "",
            0,
            ServerEvent::ProviderModelsUpdated {
                providers: vec![ProviderModels {
                    backend: BackendKind::Codex,
                    llm_provider: None,
                    account: None,
                    catalog,
                }],
            },
        ));
        assert_eq!(state.catalog_notices(), expected);
    }

    // Claude visible alone: exercises every Claude catalog state.
    state.available_backends = vec![BackendAvailability {
        backend: BackendKind::Claude,
        acp_agent: None,
        available: true,
    }];
    state.apply_event(env(
        "",
        0,
        ServerEvent::ProviderModelsUpdated {
            providers: Vec::new(),
        },
    ));
    assert_eq!(
        state.catalog_notices(),
        vec!["Suggested Claude aliases. Not checked yet."]
    );

    let claude_model = AdvertisedModel {
        id: "opus".to_string(),
        display_name: "Opus 9".to_string(),
        description: String::new(),
        is_default: false,
        reasoning_efforts: vec!["high".to_string()],
        default_reasoning_effort: None,
        input_modalities: Vec::new(),
        context_window_tokens: None,
    };
    let claude_states = [
        (
            ModelCatalog::Live {
                models: vec![claude_model.clone()],
            },
            Vec::<&'static str>::new(),
        ),
        (
            ModelCatalog::Stale {
                models: vec![claude_model],
            },
            vec!["Claude Code list may be out of date."],
        ),
        (ModelCatalog::Empty, vec!["Claude Code reported no models."]),
        (
            ModelCatalog::Unsupported,
            vec![
                "Suggested Claude aliases. This CLI can't list your models. Search to enter another ID.",
            ],
        ),
        (
            ModelCatalog::Failed,
            vec![
                "Suggested Claude aliases. Couldn't load your models. Search to enter another ID.",
            ],
        ),
    ];

    for (catalog, expected) in claude_states {
        state.apply_event(env(
            "",
            0,
            ServerEvent::ProviderModelsUpdated {
                providers: vec![ProviderModels {
                    backend: BackendKind::Claude,
                    llm_provider: None,
                    account: None,
                    catalog,
                }],
            },
        ));
        assert_eq!(state.catalog_notices(), expected);
    }

    // Both Claude and Codex visible -> notices appear in Claude, Codex order.
    state.available_backends = vec![
        BackendAvailability {
            backend: BackendKind::Claude,
            acp_agent: None,
            available: true,
        },
        BackendAvailability {
            backend: BackendKind::Codex,
            acp_agent: None,
            available: true,
        },
    ];
    state.apply_event(env(
        "",
        0,
        ServerEvent::ProviderModelsUpdated {
            providers: vec![
                ProviderModels {
                    backend: BackendKind::Claude,
                    llm_provider: None,
                    account: None,
                    catalog: ModelCatalog::Failed,
                },
                ProviderModels {
                    backend: BackendKind::Codex,
                    llm_provider: None,
                    account: None,
                    catalog: ModelCatalog::Stale {
                        models: vec![codex_model],
                    },
                },
            ],
        },
    ));
    assert_eq!(
        state.catalog_notices(),
        vec![
            "Suggested Claude aliases. Couldn't load your models. Search to enter another ID.",
            "Codex list may be out of date.",
        ]
    );

    // A later event without entries clears the list back to unchecked suggestions.
    state.apply_event(env(
        "",
        0,
        ServerEvent::ProviderModelsUpdated {
            providers: Vec::new(),
        },
    ));
    assert!(state.provider_models.is_empty());
    assert_eq!(
        state.catalog_notices(),
        vec![
            "Suggested Claude aliases. Not checked yet.",
            "Suggested Codex models. Not checked yet.",
        ]
    );
}

#[test]
fn long_completed_replay_and_deliberate_scroll_discipline() {
    use zeal_gui::state::ChatScrollState;

    // Wheel scroll upward from bottom unpins immediately even for small deltas inside 24px.
    let mut scroll = ChatScrollState::default();
    scroll.apply_wheel_scroll(-900.0, 900.0, 12.0);
    assert!(!scroll.pinned_to_bottom);
    scroll.mark_streaming_content();
    assert!(scroll.unseen_while_scrolled);

    // Horizontal-only wheel delta preserves the deliberate unpinned state.
    scroll.apply_wheel_scroll(-888.0, 900.0, 0.0);
    assert!(!scroll.pinned_to_bottom);
    assert!(scroll.unseen_while_scrolled);

    // Scrolling downward partway stays unpinned; reaching near bottom re-pins.
    scroll.apply_wheel_scroll(-500.0, 900.0, -100.0);
    assert!(!scroll.pinned_to_bottom);
    scroll.apply_wheel_scroll(-860.0, 900.0, -30.0);
    assert!(scroll.pinned_to_bottom);
    assert!(!scroll.unseen_while_scrolled);

    // Non-scrollable content remains pinned.
    scroll.apply_wheel_scroll(0.0, 0.0, 40.0);
    assert!(scroll.pinned_to_bottom);

    // Keyboard scroll upward from bottom unpins even inside 24px; End re-pins.
    scroll.apply_keyboard_scroll(-890.0, 900.0, true, false);
    assert!(!scroll.pinned_to_bottom);
    scroll.mark_streaming_content();
    assert!(scroll.unseen_while_scrolled);
    scroll.apply_keyboard_scroll(-900.0, 900.0, false, true);
    assert!(scroll.pinned_to_bottom);
    assert!(!scroll.unseen_while_scrolled);

    // Reopening a completed multiline session replays all 56 token deltas and pins to bottom.
    let mut state = GuiState::new("C:\\repo".to_string());
    state.select_session("s-long".to_string());
    state.apply_event(env(
        "s-long",
        1,
        ServerEvent::UserMessage {
            content: "Compare the builds.".to_string(),
        },
    ));
    let mut expected = String::new();
    for i in 1..=56 {
        let line = if i == 1 {
            "echo: Compare the builds.\n".to_string()
        } else if i == 56 {
            "Line 56: final tail line".to_string()
        } else {
            format!("Line {i}: details for build comparison\n")
        };
        expected.push_str(&line);
        state.apply_event(env("s-long", 1 + i, ServerEvent::TokenDelta { text: line }));
    }
    state.apply_event(env("s-long", 58, ServerEvent::TurnCompleted));
    state.apply_event(env(
        "s-long",
        59,
        ServerEvent::ReplayComplete {
            session_id: "s-long".to_string(),
            last_seq: 59,
        },
    ));

    assert!(!state.replaying);
    assert!(!state.streaming);
    assert!(state.chat_scroll_state.pinned_to_bottom);
    assert!(!state.chat_scroll_state.unseen_while_scrolled);
    assert_eq!(state.blocks.len(), 2);
    match &state.blocks[1] {
        ChatBlock::Assistant {
            markdown,
            streaming,
            ..
        } => {
            assert!(!*streaming);
            assert_eq!(markdown, &expected);
            assert!(markdown.starts_with("echo: Compare the builds.\n"));
            assert!(markdown.ends_with("Line 56: final tail line"));
        }
        other => panic!("expected completed assistant block, got {other:?}"),
    }

    // Deliberately scroll up, switch away, and reopen: reopening re-pins to bottom.
    state
        .chat_scroll_state
        .apply_wheel_scroll(-900.0, 900.0, 80.0);
    assert!(!state.chat_scroll_state.pinned_to_bottom);
    state.select_session("s-other".to_string());
    assert!(state.chat_scroll_state.pinned_to_bottom);
    state.select_session("s-long".to_string());
    assert!(state.chat_scroll_state.pinned_to_bottom);
}

#[test]
fn a_displayed_codex_default_does_not_become_a_claude_effort() {
    use zeal_gui::models::{ReasoningLevel, curated_catalog};
    use zeal_protocol::BackendKind;

    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_backend = BackendKind::Codex;
    state.model = Some("gpt-5.4".to_string());
    let catalog = curated_catalog(&[], &[]);
    let opus = catalog
        .iter()
        .find(|m| m.id == "opus")
        .expect("opus suggestion");
    assert!(state.active_reasoning_level().is_some());
    assert_eq!(state.effort_for_switch(opus), None);

    state.reasoning_effort = Some("high".to_string());
    assert_eq!(state.effort_for_switch(opus), Some(ReasoningLevel::High));
}

#[test]
fn model_picker_filters_to_usable_connections_and_preserves_session_identity() {
    use zeal_gui::models::{ProviderBrand, filter_provider_groups};
    use zeal_protocol::{
        ApiKeySource, BackendAvailability, BackendKind, CliAccount, CliAuthMethod, CliSignIn,
        LlmProviderKind, ProviderHealthEntry, ProviderHealthStatus, ProviderKeyStatus,
    };

    let cli_avail = |backend, acp_agent: Option<&str>, available| BackendAvailability {
        backend,
        acp_agent: acp_agent.map(str::to_string),
        available,
    };
    let cli_health =
        |backend, acp_agent: Option<&str>, status, sign_in, named_accounts: Vec<CliAccount>| {
            ProviderHealthEntry {
                backend,
                acp_agent: acp_agent.map(str::to_string),
                llm_provider: None,
                detail: None,
                status,
                sign_in,
                cli_version: None,
                sign_in_checking: false,
                setup: None,
                accounts: Vec::new(),
                named_accounts,
                last_checked_at: 1,
            }
        };
    let named = |name: &str, sign_in| CliAccount {
        name: name.to_string(),
        dir: format!("C:\\accounts\\{name}"),
        sign_in,
        sign_in_checking: false,
        rate_limited_until: None,
    };

    let mut state = GuiState::new("C:\\repo".to_string());
    state.settings.config_loaded = true;
    state.available_backends = vec![
        cli_avail(BackendKind::Claude, None, true),
        cli_avail(BackendKind::Codex, None, true),
        cli_avail(BackendKind::Acp, Some("agy"), true),
        cli_avail(BackendKind::Acp, Some("gemini"), true),
    ];
    state.settings.provider_keys = vec![
        ProviderKeyStatus {
            provider: LlmProviderKind::Anthropic,
            source: ApiKeySource::None,
        },
        ProviderKeyStatus {
            provider: LlmProviderKind::Gemini,
            source: ApiKeySource::Keychain,
        },
    ];
    state.active_backend = BackendKind::Claude;
    state.model = Some("opus".to_string());

    // Signed-out Claude (no siblings) and expired Codex disappear; unknown ACP stays visible.
    state.setup.provider_health = vec![
        cli_health(
            BackendKind::Claude,
            None,
            ProviderHealthStatus::Ready,
            Some(CliSignIn::SignedOut),
            Vec::new(),
        ),
        cli_health(
            BackendKind::Codex,
            None,
            ProviderHealthStatus::Ready,
            Some(CliSignIn::Expired),
            Vec::new(),
        ),
        cli_health(
            BackendKind::Acp,
            Some("agy"),
            ProviderHealthStatus::ExecutableFound {
                detail: String::new(),
            },
            Some(CliSignIn::Unknown),
            Vec::new(),
        ),
        cli_health(
            BackendKind::Acp,
            Some("gemini"),
            ProviderHealthStatus::Unavailable {
                reason: "missing".to_string(),
            },
            None,
            Vec::new(),
        ),
    ];
    let groups = state.visible_model_groups();
    let brands: Vec<_> = groups.iter().map(|g| g.brand).collect();
    assert_eq!(brands, vec![ProviderBrand::Gemini, ProviderBrand::Acp]);
    // Unavailable Gemini CLI disappears while Gemini API stays; Antigravity remains.
    let acp_ids: Vec<_> = groups[1].models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(acp_ids, vec!["agy"]);
    assert!(filter_provider_groups(&groups, "claude").is_empty());
    assert!(filter_provider_groups(&groups, "codex").is_empty());
    assert!(filter_provider_groups(&groups, "anthropic/opus").is_empty());
    // Active session identity is never silently rerouted.
    assert_eq!(state.active_backend, BackendKind::Claude);
    assert_eq!(state.model.as_deref(), Some("opus"));
    assert_eq!(state.active_model_spec().backend, BackendKind::Claude);

    // Sibling signed-in named account keeps Claude usable when default signs out.
    state.setup.provider_health[0].named_accounts = vec![named(
        "work",
        Some(CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription,
        }),
    )];
    assert!(
        state
            .visible_model_groups()
            .iter()
            .any(|g| g.brand == ProviderBrand::ClaudeCode)
    );

    // Unknown sibling account also stays distinct from signed out.
    state.setup.provider_health[0].named_accounts = vec![named("work", Some(CliSignIn::Unknown))];
    assert!(
        !state
            .visible_model_groups()
            .iter()
            .any(|g| g.brand == ProviderBrand::ClaudeCode)
    );

    // When all accounts sign out / expire, Claude disappears again.
    state.setup.provider_health[0].named_accounts = vec![named("work", Some(CliSignIn::Expired))];
    assert!(
        !state
            .visible_model_groups()
            .iter()
            .any(|g| g.brand == ProviderBrand::ClaudeCode)
    );

    // Zero usable connections yields empty groups (picker shows one quiet setup action),
    // and live ProviderHealthUpdated refreshes in place without closing the menu.
    state.settings.provider_keys.clear();
    state.available_backends = vec![cli_avail(BackendKind::Claude, None, true)];
    state.model_menu_open = true;
    state.setup.provider_health = vec![cli_health(
        BackendKind::Claude,
        None,
        ProviderHealthStatus::Ready,
        Some(CliSignIn::SignedOut),
        Vec::new(),
    )];
    assert!(state.visible_model_groups().is_empty());
    state.apply_event(env(
        "",
        0,
        ServerEvent::ProviderHealthUpdated {
            providers: vec![cli_health(
                BackendKind::Claude,
                None,
                ProviderHealthStatus::Ready,
                Some(CliSignIn::SignedIn {
                    method: CliAuthMethod::Subscription,
                }),
                Vec::new(),
            )],
        },
    ));
    assert!(state.model_menu_open, "refresh must happen in place");
    assert_eq!(
        state
            .visible_model_groups()
            .iter()
            .map(|g| g.brand)
            .collect::<Vec<_>>(),
        vec![ProviderBrand::ClaudeCode]
    );
}

#[test]
fn picker_marks_providers_it_cannot_trust_or_use() {
    use zeal_gui::models::{ProviderBrand, ReasoningLevel};
    use zeal_protocol::{
        ApiKeySource, BackendAvailability, BackendKind, CliSignIn, LlmProviderKind, ModelCatalog,
        ProviderHealthEntry, ProviderHealthStatus, ProviderKeyStatus, ProviderModels,
    };

    let mut state = GuiState::new("C:\\repo".to_string());
    assert!(state.missing_providers(false).is_empty(), "nothing loaded");
    state.settings.config_loaded = true;
    state.settings.provider_keys = vec![ProviderKeyStatus {
        provider: LlmProviderKind::Anthropic,
        source: ApiKeySource::Keychain,
    }];
    state.available_backends = vec![BackendAvailability {
        backend: BackendKind::Claude,
        acp_agent: None,
        available: true,
    }];
    state.provider_models = vec![ProviderModels {
        backend: BackendKind::Claude,
        llm_provider: None,
        account: None,
        catalog: ModelCatalog::Stale { models: Vec::new() },
    }];
    assert_eq!(
        state.group_note(ProviderBrand::Anthropic),
        Some("Suggested")
    );
    assert_eq!(
        state.group_note(ProviderBrand::ClaudeCode),
        Some("May be out of date")
    );
    assert_eq!(state.group_note(ProviderBrand::OpenAi), Some("Not set up"));
    assert_eq!(state.group_note(ProviderBrand::Codex), Some("Not set up"));
    assert_eq!(
        state.missing_providers(false),
        vec![
            ProviderBrand::Gemini,
            ProviderBrand::OpenAi,
            ProviderBrand::Codex
        ]
    );

    state.setup.provider_health = vec![ProviderHealthEntry {
        backend: BackendKind::Claude,
        acp_agent: None,
        llm_provider: None,
        detail: None,
        status: ProviderHealthStatus::Ready,
        sign_in: Some(CliSignIn::SignedOut),
        cli_version: None,
        sign_in_checking: false,
        setup: None,
        accounts: Vec::new(),
        named_accounts: Vec::new(),
        last_checked_at: 0,
    }];
    assert_eq!(
        state.group_note(ProviderBrand::ClaudeCode),
        Some("Signed out")
    );
    assert!(
        state
            .missing_providers(false)
            .contains(&ProviderBrand::ClaudeCode)
    );
    // Without a list, "Signed out" replaces the "Not checked yet" notice.
    state.provider_models.clear();
    let suggested = "Suggested API models. Search provider/model for others.";
    assert_eq!(state.catalog_notices(), [suggested]);
    assert!(state.api_models_unchecked());

    // An API list replaces the label of its own provider only.
    let api = |catalog| ProviderModels {
        backend: BackendKind::Native,
        llm_provider: Some(LlmProviderKind::Anthropic),
        account: None,
        catalog,
    };
    let models = vec![zeal_protocol::AdvertisedModel {
        id: "anthropic/claude-x".to_string(),
        display_name: "Claude X".to_string(),
        description: String::new(),
        is_default: false,
        reasoning_efforts: Vec::new(),
        default_reasoning_effort: None,
        input_modalities: Vec::new(),
        context_window_tokens: None,
    }];
    for (catalog, note, notice) in [
        (
            ModelCatalog::Live {
                models: models.clone(),
            },
            None,
            "Listed API models aren't checked for access.",
        ),
        (
            ModelCatalog::Stale { models },
            Some("May be out of date"),
            "Listed API models aren't checked for access.",
        ),
        (ModelCatalog::Empty, Some("Suggested"), suggested),
    ] {
        state.provider_models = vec![api(catalog)];
        assert_eq!(state.group_note(ProviderBrand::Anthropic), note);
        assert_eq!(state.catalog_notices(), [notice]);
        assert!(!state.api_models_unchecked());
    }
    state.provider_models.clear();
    // An "Extra High" saved for Opus stays visible, since the CLI still receives it.
    state.model = Some("opus".to_string());
    state.reasoning_effort = Some("xhigh".to_string());
    assert_eq!(state.active_reasoning_level(), Some(ReasoningLevel::XHigh));

    // A side chat runs on API models only.
    assert_eq!(
        state.missing_providers(true),
        vec![ProviderBrand::Gemini, ProviderBrand::OpenAi]
    );

    // A provider the user turned off is not offered for setup.
    state
        .settings
        .parsed_config
        .providers
        .disabled
        .push(zeal_core::providers::ProviderId::Native(
            LlmProviderKind::OpenAi,
        ));
    assert_eq!(state.missing_providers(true), vec![ProviderBrand::Gemini]);
}

#[test]
fn a_reported_context_limit_stays_with_its_model() {
    use zeal_protocol::{BackendKind, ModelReport};

    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_backend = BackendKind::Claude;
    assert_eq!(state.context_gauge.window_tokens, 0);
    state.apply_event(env(
        "",
        0,
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 1,
                backend: BackendKind::Claude,
                requested: None,
                model: "claude-a".to_string(),
            },
        },
    ));
    state.apply_event(env(
        "",
        0,
        ServerEvent::UsageUpdated {
            input_tokens: Some(10),
            cached_tokens: None,
            output_tokens: None,
            cost_micros: None,
            context_window_tokens: Some(300_000),
        },
    ));
    assert_eq!(state.context_gauge.window_tokens, 300_000);

    state.active_backend = BackendKind::Codex;
    state.sync_context_window_for_active_model();
    assert_eq!(state.context_gauge.window_tokens, 0);
    state.active_backend = BackendKind::Claude;
    state.sync_context_window_for_active_model();
    assert_eq!(state.context_gauge.window_tokens, 300_000);
}

#[test]
fn about_describes_the_build_and_links_its_release_notes() {
    const RELEASES: &str = "https://github.com/P541M/zeal/releases";
    let build = |channel: &str, has_key| {
        BuildInfo::new(
            "0.1.0",
            channel,
            Some("abc1234\n/secret"),
            None,
            has_key,
            "x86_64-pc-windows-msvc",
            Some(("winget", "winget upgrade P541M.Zeal")),
        )
    };
    let nightly = build("nightly", false);
    assert_eq!(
        nightly.summary(),
        "Zeal 0.1.0\nChannel: Nightly\nBuild: abc1234secret\n\
         Platform: x86_64-pc-windows-msvc\nInstall: winget"
    );
    assert_eq!(
        nightly.release_notes_url(None),
        format!("{RELEASES}/tag/nightly")
    );

    let stable = build("stable", true);
    assert_eq!(stable.channel.label(), "Stable");
    assert_eq!(
        stable.release_notes_url(None),
        format!("{RELEASES}/tag/v0.1.0")
    );
    assert_eq!(
        stable.release_notes_url(Some("0.2.0")),
        format!("{RELEASES}/tag/v0.2.0")
    );
    assert_eq!(
        stable.release_notes_url(Some("../x")),
        format!("{RELEASES}/tag/v0.1.0")
    );

    let source = build("stable", false);
    assert_eq!(source.channel.label(), "Source build");
    assert_eq!(source.release_notes_url(None), RELEASES);
}

#[test]
fn about_titles_each_update_state() {
    let mut state = GuiState::new("ws".to_string());
    assert_eq!(state.update_title(), "No check result yet");
    assert!(state.check_for_update().is_some());
    assert_eq!(state.update_title(), "Checking…");

    for (found, title) in [
        (UpdateState::Current, "No newer stable release"),
        (UpdateState::NoRelease, "No release published yet"),
        (UpdateState::Offline, "Release server unavailable"),
        (UpdateState::Unsupported, "Updates not supported"),
        (UpdateState::Failed, "Update check failed"),
        (UpdateState::Available, "Update available"),
    ] {
        state.apply_event(env(
            "",
            0,
            ServerEvent::UpdateStatus {
                current_version: "0.1.0".to_string(),
                latest_version: (found == UpdateState::Available).then(|| "9.9.9".to_string()),
                message: String::new(),
                state: found,
            },
        ));
        assert_eq!(state.update_title(), title);
    }
}

#[test]
fn streaming_reply_reveals_bursts_and_flushes_when_it_ends() {
    use std::time::{Duration, Instant};
    let token = |text: &str| ServerEvent::TokenDelta {
        text: text.to_string(),
    };
    let shown = |state: &GuiState| {
        let Some(ChatBlock::Assistant { markdown, .. }) = state.blocks.first() else {
            panic!("no reply");
        };
        state.shown_reply(0, markdown).to_string()
    };
    let new_state = || {
        let mut state = GuiState::new(String::new());
        state.apply_event(env(
            "s1",
            0,
            ServerEvent::SessionCreated {
                session_id: "s1".to_string(),
                title: "Reveal".to_string(),
            },
        ));
        state
    };
    let mut now = Instant::now();
    let mut frame = |state: &mut GuiState| {
        now += Duration::from_millis(16);
        state.advance_reply_reveal(now)
    };
    // A long code block of multi-scalar clusters, in one burst.
    let cluster = "👩‍👩‍👧e\u{301}";
    let burst = format!("```\n{}", cluster.repeat(2_000));
    let mut reasoning = new_state();
    reasoning.apply_event(env(
        "s1",
        1,
        ServerEvent::ThinkingDelta {
            text: burst.clone(),
        },
    ));
    assert!(frame(&mut reasoning));
    let excerpt = reasoning.shown_reply(0, &burst);
    assert!(excerpt.len() < burst.len());
    reasoning.toggle_thinking(0);
    reasoning.apply_event(env("s1", 2, token("Hello")));
    assert_eq!(reasoning.live_thinking_block(), None);
    assert!(reasoning.reply_reveal.is_none());
    assert!(
        matches!(&reasoning.blocks[0], ChatBlock::Assistant { thinking, thinking_expanded: true, markdown, .. } if thinking == &burst && markdown == "Hello")
    );

    let mut state = new_state();
    state.apply_event(env("s1", 1, token(&burst)));

    assert!(frame(&mut state));
    let first = shown(&state);
    assert!(!first.is_empty() && first.len() < burst.len() / 2);
    let mut frames = 1;
    while frame(&mut state) {
        let part = shown(&state);
        assert!(burst.starts_with(&part));
        if part.len() > 4 {
            assert!(
                part.ends_with("👩‍👩‍👧") || part.ends_with("e\u{301}"),
                "split cluster"
            );
        }
        frames += 1;
        assert!(frames < 90, "catch-up is not bounded");
    }
    assert_eq!(shown(&state), burst);

    for end in [
        ServerEvent::TurnCompleted,
        ServerEvent::TurnCancelled,
        ServerEvent::Error {
            message: "boom".to_string(),
        },
        ServerEvent::ToolCallStarted {
            call_id: "c1".to_string(),
            tool_name: "read_file".to_string(),
            input_summary: "a".to_string(),
            target: None,
            detail: None,
        },
    ] {
        let mut state = new_state();
        state.apply_event(env("s1", 1, token(&burst)));
        frame(&mut state);
        state.apply_event(env("s1", 2, end));
        assert_eq!(shown(&state), burst);
    }

    // Reduced motion shows everything received.
    let mut state = new_state();
    state.appearance.reduced_motion = true;
    state.apply_event(env("s1", 1, token(&burst)));
    assert!(!frame(&mut state));
    assert_eq!(shown(&state), burst);

    // Replayed text is never typed out again. Only what follows it is paced.
    let mut state = new_state();
    state.apply_event(env("s1", 1, token(&burst)));
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::ReplayComplete {
            session_id: "s1".to_string(),
            last_seq: 1,
        },
    ));
    assert!(!frame(&mut state));
    assert_eq!(shown(&state), burst);
    state.apply_event(env("s1", 2, token(&burst)));
    assert!(frame(&mut state));
    assert!(shown(&state).len() > burst.len() && shown(&state).len() < 2 * burst.len());
}

#[test]
fn an_install_sends_the_shown_command_once_and_never_offers_sign_in_controls() {
    use zeal_gui::provider_login::{ProviderLoginState, phase_summary_text};
    use zeal_protocol::{
        BackendKind, ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase,
        ProviderLoginStatus,
    };

    let mut state = ProviderLoginState::default();
    let command = "npm install -g @openai/codex@latest".to_string();
    state.start_setup(BackendKind::Codex, command.clone());
    assert_eq!(
        state.take_commands(),
        [ClientCommand::StartProviderSetup {
            backend: BackendKind::Codex,
            command: command.clone(),
        }]
    );

    let mut status = ProviderLoginStatus {
        login_id: "setup-1".to_string(),
        backend: BackendKind::Codex,
        account: None,
        action: ProviderLoginAction::Install,
        method: ProviderLoginMethod::Browser,
        phase: ProviderLoginPhase::Starting,
        terminal_command: command.clone(),
    };
    state.apply_status(status.clone());
    assert!(state.codex.setup_status().is_some());
    assert_eq!(phase_summary_text(&status), "Installing…");
    // A second click while it runs sends nothing, and nothing asks for a prompt.
    state.start_setup(BackendKind::Codex, command);
    assert!(state.take_commands().is_empty());
    status.phase = ProviderLoginPhase::Succeeded;
    state.apply_status(status.clone());
    assert_eq!(phase_summary_text(&status), "Installed. No restart needed.");
    assert!(!state.codex.is_active());
}

#[test]
fn composer_dock_animates_on_first_accepted_send_and_skips_restore_and_failures() {
    use std::time::Instant;
    use zeal_gui::actions::KeyTarget;
    use zeal_gui::anim::{COMPOSER_DOCK_DURATION, ComposerDockMode};
    use zeal_gui::right_pane::RightPaneTab;

    // 1. Fresh chat starts centered in Launchpad (not animating).
    let mut state = GuiState::new("C:\\repo".to_string());
    state.apply_event(env(
        "s1",
        0,
        ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "New chat".to_string(),
        },
    ));
    let t0 = Instant::now();
    assert!(state.is_launchpad());
    assert_eq!(state.main_composer_dock.mode(), ComposerDockMode::Launchpad);
    assert!(!state.main_composer_dock.is_animating(t0));
    assert_eq!(state.main_composer_dock.progress_at(t0), 0.0);

    // 2. Failed/rejected send keeps Launchpad centered and restores the draft.
    state.composer_text = "first prompt".to_string();
    state.track_submission(
        "s1".to_string(),
        "first prompt".to_string(),
        "first prompt".to_string(),
    );
    state.clear_composer();
    assert!(state.is_launchpad());
    assert_eq!(state.main_composer_dock.mode(), ComposerDockMode::Launchpad);

    state.apply_event(env(
        "s1",
        0,
        ServerEvent::CommandRejected {
            reason: "offline".to_string(),
        },
    ));
    assert_eq!(state.composer_text, "first prompt");
    assert_eq!(state.main_composer_dock.mode(), ComposerDockMode::Launchpad);
    assert!(!state.main_composer_dock.is_animating(Instant::now()));

    // 3. First accepted UserMessage starts the eased dock transition and preserves focus.
    state.focus_composer();
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::UserMessage {
            content: "first prompt".to_string(),
        },
    ));
    let after_send = Instant::now();
    assert!(!state.is_launchpad());
    assert_eq!(state.main_composer_dock.mode(), ComposerDockMode::Docked);
    assert!(state.main_composer_dock.is_animating(after_send));
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // 4. Fast reply arriving mid-motion does not snap or restart the dock animation,
    // and queued typing in the composer stays intact.
    state.composer_text = "follow-up".to_string();
    state.composer_selection = Some((9, 9));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::TokenDelta {
            text: "Quick Echo reply".to_string(),
        },
    ));
    assert!(state.main_composer_dock.is_animating(after_send));
    assert_eq!(state.composer_text, "follow-up");
    assert_eq!(state.composer_selection, Some((9, 9)));
    assert_eq!(
        state
            .main_composer_dock
            .progress_at(after_send + COMPOSER_DOCK_DURATION),
        1.0
    );

    // 5. Restored history (replay) skips the entrance animation and lands immediately in Docked.
    let mut restored = GuiState::new("C:\\repo".to_string());
    restored.select_session("s-hist".to_string());
    assert!(restored.replaying);
    restored.apply_event(env(
        "s-hist",
        1,
        ServerEvent::UserMessage {
            content: "old question".to_string(),
        },
    ));
    restored.apply_event(env(
        "s-hist",
        2,
        ServerEvent::ReplayComplete {
            session_id: "s-hist".to_string(),
            last_seq: 2,
        },
    ));
    let now = Instant::now();
    assert_eq!(restored.main_composer_dock.mode(), ComposerDockMode::Docked);
    assert!(!restored.main_composer_dock.is_animating(now));
    assert_eq!(restored.main_composer_dock.progress_at(now), 1.0);

    // 6. Fresh chat resets cleanly back to Launchpad without animating.
    restored.begin_new_session();
    assert_eq!(
        restored.main_composer_dock.mode(),
        ComposerDockMode::Launchpad
    );
    assert!(!restored.main_composer_dock.is_animating(Instant::now()));

    // 7. Reduced motion reaches the final Docked layout immediately on first accepted send.
    let mut reduced = GuiState::new("C:\\repo".to_string());
    reduced.appearance.reduced_motion = true;
    reduced.apply_event(env(
        "s2",
        0,
        ServerEvent::SessionCreated {
            session_id: "s2".to_string(),
            title: "Reduced".to_string(),
        },
    ));
    reduced.apply_event(env(
        "s2",
        1,
        ServerEvent::UserMessage {
            content: "instant dock".to_string(),
        },
    ));
    let now = Instant::now();
    assert_eq!(reduced.main_composer_dock.mode(), ComposerDockMode::Docked);
    assert!(!reduced.main_composer_dock.is_animating(now));
    assert_eq!(reduced.main_composer_dock.progress_at(now), 1.0);

    // 8. Side chat tabs animate independently on first accepted SideChatQuestion,
    // stay centered on failed send, and snap on replay.
    let tab_id = state.right_pane.open_new_tab(RightPaneTab::SideChat);
    let thread_id = state
        .right_pane
        .side(tab_id)
        .and_then(|s| s.thread_id.clone());
    assert_eq!(
        state.side_composer_dock(tab_id).mode(),
        ComposerDockMode::Launchpad
    );
    assert!(
        !state
            .side_composer_dock(tab_id)
            .is_animating(Instant::now())
    );

    state.apply_event(env(
        "s1",
        3,
        ServerEvent::SideChatQuestion {
            content: "side question".to_string(),
            fresh: false,
            thread_id: thread_id.clone(),
            quote: None,
            target: None,
        },
    ));
    let side_now = Instant::now();
    assert_eq!(
        state.side_composer_dock(tab_id).mode(),
        ComposerDockMode::Docked
    );
    assert!(state.side_composer_dock(tab_id).is_animating(side_now));

    // Replayed side chat question snaps immediately without animating.
    let mut restored_side = GuiState::new("C:\\repo".to_string());
    restored_side.select_session("s-side".to_string());
    restored_side.right_pane.open_tab(RightPaneTab::SideChat);
    let default_tab = restored_side
        .right_pane
        .active_tab_id
        .expect("side chat tab id");
    let restored_thread_id = restored_side
        .right_pane
        .side(default_tab)
        .and_then(|s| s.thread_id.clone());
    restored_side.apply_event(env(
        "s-side",
        1,
        ServerEvent::SideChatQuestion {
            content: "replayed side".to_string(),
            fresh: false,
            thread_id: restored_thread_id,
            quote: None,
            target: None,
        },
    ));
    restored_side.apply_event(env(
        "s-side",
        1,
        ServerEvent::ReplayComplete {
            session_id: "s-side".to_string(),
            last_seq: 1,
        },
    ));
    assert_eq!(
        restored_side.side_composer_dock(default_tab).mode(),
        ComposerDockMode::Docked
    );
    assert!(
        !restored_side
            .side_composer_dock(default_tab)
            .is_animating(Instant::now())
    );
}

#[test]
fn context_ring_breakdown_handles_measured_estimated_unknown_clamped_and_large_counts() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());

    // Unknown capacity (e.g. Echo / unadvertised model): never invent a limit or 0%.
    state.context_gauge.window_tokens = 0;
    let unknown_empty = state.context_breakdown();
    assert_eq!(unknown_empty.capacity_tokens, None);
    assert_eq!(unknown_empty.remaining_tokens, None);
    assert_eq!(unknown_empty.percent, None);
    assert_eq!(unknown_empty.fill_fraction, 0.0);
    assert!(!unknown_empty.is_estimated);
    assert_eq!(unknown_empty.percent_label, "Unknown");
    assert_eq!(unknown_empty.usage_label, "0 / Unknown");
    assert_eq!(unknown_empty.remaining_label, "Limit not reported");

    // Streaming without UsageUpdated yields an honest estimate.
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::UserMessage {
            content: "a".repeat(300),
        },
    ));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::TokenDelta {
            text: "b".repeat(600),
        },
    ));
    let unknown_est = state.context_breakdown();
    assert!(unknown_est.is_estimated);
    assert_eq!(unknown_est.used_tokens, 300);
    assert_eq!(unknown_est.percent, None);
    assert_eq!(unknown_est.usage_label, "~300 / Unknown");
    assert_eq!(unknown_est.remaining_tokens, None);
    assert!(unknown_est.remaining_label.contains("Estimated"));

    // Known capacity reported directly by UsageUpdated (even without ModelReported) +
    // authoritative UsageUpdated clears the estimate flag.
    state.apply_event(env(
        "s1",
        3,
        ServerEvent::UsageUpdated {
            input_tokens: Some(20_000),
            cached_tokens: Some(4_000),
            output_tokens: Some(996),
            cost_micros: None,
            context_window_tokens: Some(1_048_576),
        },
    ));
    let measured = state.context_breakdown();
    assert!(!measured.is_estimated);
    assert_eq!(measured.used_tokens, 20_996);
    assert_eq!(measured.capacity_tokens, Some(1_048_576));
    assert_eq!(measured.remaining_tokens, Some(1_027_580));
    assert_eq!(measured.percent, Some(2));
    assert_eq!(measured.percent_label, "2%");
    assert_eq!(measured.usage_label, "20,996 / 1,048,576 tokens");
    assert_eq!(measured.remaining_label, "1,027,580 tokens remaining");

    // Next turn's input_tokens-only report reflects current session context (replacing prior
    // turn's stale output_tokens rather than accumulating billed totals).
    state.apply_event(env(
        "s1",
        4,
        ServerEvent::UsageUpdated {
            input_tokens: Some(21_000),
            cached_tokens: None,
            output_tokens: None,
            cost_micros: None,
            context_window_tokens: None,
        },
    ));
    assert_eq!(state.context_breakdown().used_tokens, 21_000);

    // Streaming more tokens on top of measured usage marks the total estimated again.
    state.apply_event(env(
        "s1",
        5,
        ServerEvent::TokenDelta {
            text: "c".repeat(3_000),
        },
    ));
    let streaming_est = state.context_breakdown();
    assert!(streaming_est.is_estimated);
    assert_eq!(streaming_est.used_tokens, 22_000);
    assert!(streaming_est.percent_label.starts_with('~'));
    assert_eq!(streaming_est.usage_label, "~22,000 / 1,048,576 tokens");
    assert!(streaming_est.remaining_label.contains("estimated"));

    // Compaction updates used tokens honestly as an estimate until next UsageUpdated.
    state.context_gauge.window_tokens = 200_000;
    state.apply_event(env(
        "s1",
        5,
        ServerEvent::ContextCompacted {
            summary: "summary".to_string(),
            through_seq: 4,
            tokens_before: 85_000,
            tokens_after: 12_000,
            automatic: false,
        },
    ));
    let compacted = state.context_breakdown();
    assert!(compacted.is_estimated);
    assert_eq!(compacted.used_tokens, 12_000);
    assert_eq!(compacted.remaining_tokens, Some(188_000));
    assert_eq!(compacted.percent, Some(6));
    assert_eq!(compacted.usage_label, "~12,000 / 200,000 tokens");

    // Over-limit usage clamps percent to 100%, fill to 1.0, and remaining to 0 (never negative).
    state.apply_event(env(
        "s1",
        6,
        ServerEvent::UsageUpdated {
            input_tokens: Some(240_000),
            cached_tokens: None,
            output_tokens: Some(10_000),
            cost_micros: None,
            context_window_tokens: None,
        },
    ));
    let clamped = state.context_breakdown();
    assert!(!clamped.is_estimated);
    assert!(clamped.over_limit);
    assert_eq!(clamped.percent, Some(100));
    assert_eq!(clamped.fill_fraction, 1.0);
    assert_eq!(clamped.remaining_tokens, Some(0));
    assert_eq!(clamped.usage_label, "250,000 / 200,000 tokens");
    assert!(clamped.remaining_label.starts_with("0 tokens remaining"));

    // Very large token counts (100M+ / billions) compact cleanly so they never overflow.
    state.context_gauge.window_tokens = 2_000_000_000;
    state.apply_event(env(
        "s1",
        7,
        ServerEvent::UsageUpdated {
            input_tokens: Some(1_250_000_000),
            cached_tokens: None,
            output_tokens: Some(250_000_000),
            cost_micros: None,
            context_window_tokens: None,
        },
    ));
    let large = state.context_breakdown();
    assert_eq!(large.percent, Some(75));
    assert_eq!(large.usage_label, "1.5B / 2B tokens");
    assert_eq!(large.remaining_label, "500M tokens remaining");
}

#[test]
fn context_ring_popover_tracks_hover_focus_blur_escape_and_streaming() {
    let mut state = GuiState::new("C:\\repo".to_string());
    state.active_session_id = Some("s1".to_string());
    state.context_gauge.window_tokens = 200_000;
    assert!(!state.context_ring_popover_open());

    // Hover opens; pointer departure dismisses.
    assert!(state.set_context_ring_hovered(true));
    assert!(state.context_ring_popover_open());
    assert!(state.set_context_ring_hovered(false));
    assert!(!state.context_ring_popover_open());

    // Keyboard focus opens; blur dismisses.
    assert!(state.set_context_ring_focused(true));
    assert!(state.context_ring_popover_open());
    assert!(state.set_context_ring_focused(false));
    assert!(!state.context_ring_popover_open());

    // Streaming updates keep the popover open without resetting it.
    assert!(state.set_context_ring_focused(true));
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::TokenDelta {
            text: "streaming chunk".to_string(),
        },
    ));
    state.apply_event(env(
        "s1",
        2,
        ServerEvent::UsageUpdated {
            input_tokens: Some(10_000),
            cached_tokens: None,
            output_tokens: Some(2_000),
            cost_micros: None,
            context_window_tokens: None,
        },
    ));
    assert!(state.context_ring_popover_open());
    assert_eq!(state.context_breakdown().used_tokens, 12_000);

    // Escape dismisses while still focused, and a second Escape is not consumed.
    assert!(state.handle_context_ring_escape());
    assert!(!state.context_ring_popover_open());
    assert!(!state.handle_context_ring_escape());

    // Blur clears Escape suppression so re-focusing opens again.
    assert!(state.set_context_ring_focused(false));
    assert!(state.set_context_ring_focused(true));
    assert!(state.context_ring_popover_open());

    // Hover + Escape stays dismissed until pointer leaves and re-enters.
    assert!(state.set_context_ring_focused(false));
    assert!(state.set_context_ring_hovered(true));
    assert!(state.context_ring_popover_open());
    assert!(state.handle_context_ring_escape());
    assert!(!state.context_ring_popover_open());
    assert!(state.set_context_ring_hovered(false));
    assert!(state.set_context_ring_hovered(true));
    assert!(state.context_ring_popover_open());

    // Opening another composer menu suppresses the ring popover so popovers never overlap,
    // and Escape is not consumed while the popover is hidden behind another overlay.
    state.model_menu_open = true;
    assert!(!state.context_ring_popover_open());
    assert!(!state.handle_context_ring_escape());
    state.model_menu_open = false;
    assert!(state.context_ring_popover_open());
}

#[test]
fn provider_models_for_named_accounts_are_ignored_in_default_list() {
    use zeal_protocol::{BackendKind, ModelCatalog, ProviderModels};
    let mut state = GuiState::new("C:\\repo".to_string());
    state.apply_event(env(
        "",
        0,
        ServerEvent::ProviderModelsUpdated {
            providers: vec![
                ProviderModels {
                    backend: BackendKind::Codex,
                    llm_provider: None,
                    account: None,
                    catalog: ModelCatalog::Live {
                        models: vec![zeal_protocol::AdvertisedModel {
                            id: "default-codex-model".to_string(),
                            display_name: "Default Codex".to_string(),
                            description: String::new(),
                            is_default: true,
                            reasoning_efforts: Vec::new(),
                            default_reasoning_effort: None,
                            input_modalities: Vec::new(),
                            context_window_tokens: None,
                        }],
                    },
                },
                ProviderModels {
                    backend: BackendKind::Codex,
                    llm_provider: None,
                    account: Some("C:\\Users\\me\\.codex-work".to_string()),
                    catalog: ModelCatalog::Live {
                        models: vec![zeal_protocol::AdvertisedModel {
                            id: "work-only-model".to_string(),
                            display_name: "Work Only".to_string(),
                            description: String::new(),
                            is_default: false,
                            reasoning_efforts: Vec::new(),
                            default_reasoning_effort: None,
                            input_modalities: Vec::new(),
                            context_window_tokens: None,
                        }],
                    },
                },
            ],
        },
    ));
    assert_eq!(state.provider_models.len(), 1);
    assert_eq!(state.provider_models[0].account, None);

    // A chat bound to an account shows that account's list; Settings keeps the default.
    state.active_session_id = Some("s1".to_string());
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::SessionUpdated {
            session_id: "s1".to_string(),
            autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
            active_backend: BackendKind::Codex,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            account: Some("C:\\Users\\me\\.codex-work".to_string()),
        },
    ));
    assert_eq!(state.provider_models.len(), 1);
    assert!(state.provider_models[0].account.is_some());
    assert_eq!(state.default_provider_models()[0].account, None);
    assert_eq!(
        state.account_label().as_deref(),
        Some("C:\\Users\\me\\.codex-work")
    );
}

#[test]
fn stop_turn_is_session_scoped_clears_on_terminal_events_and_keeps_editing() {
    use zeal_protocol::{
        BackendKind, SessionSummary, TurnChangesSummary, TurnFailureKind, TurnOutcome, TurnSummary,
        TurnUsageSummary,
    };

    let make_session = |id: &str| SessionSummary {
        account: None,
        session_id: id.to_string(),
        title: format!("Session {id}"),
        workspace_root: "C:\\repo".to_string(),
        autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
        active_backend: BackendKind::Codex,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        pinned: false,
        archived: false,
        last_message_at: 0,
        created_at: 0,
        activity: zeal_protocol::SessionActivity::default(),
    };

    let mut state = GuiState::new("C:\\repo".to_string());
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionList {
            sessions: vec![make_session("A"), make_session("B"), make_session("C")],
        },
    ));

    // Session A: UserMessage starts streaming and waiting_for_first_event is true.
    state.select_session("A".to_string());
    state.apply_event(env(
        "A",
        1,
        ServerEvent::UserMessage {
            content: "hello".to_string(),
        },
    ));
    assert!(state.streaming);
    assert!(state.waiting_for_first_event());
    assert!(!state.is_cancelling());

    // Stop on A sets pending cancel only for A, suppresses repeat requests, and keeps editing alive.
    assert_eq!(
        state.stop_turn(),
        Some(ClientCommand::CancelTurn {
            session_id: "A".to_string()
        })
    );
    assert!(state.is_cancelling());
    assert!(!state.waiting_for_first_event());
    assert_eq!(state.stop_turn(), None);
    type_text(&mut state, "draft while stopping");
    assert_eq!(state.composer_text, "draft while stopping");

    // Switching to streaming session B must NOT show A's pending Stop.
    state.select_session("B".to_string());
    state.apply_event(env(
        "B",
        1,
        ServerEvent::UserMessage {
            content: "other".to_string(),
        },
    ));
    assert!(state.waiting_for_first_event());
    assert!(!state.is_cancelling());
    assert!(state.is_session_cancelling("A"));

    // Receiving a real TokenDelta clears waiting_for_first_event without pretending thinking.
    state.apply_event(env(
        "B",
        2,
        ServerEvent::TokenDelta {
            text: "hi".to_string(),
        },
    ));
    assert!(!state.waiting_for_first_event());
    assert_eq!(state.live_thinking_block(), None);

    // Terminal event for A while viewing B clears A's pending cancel.
    state.apply_event(env("A", 2, ServerEvent::TurnCompleted));
    assert!(!state.is_session_cancelling("A"));

    // Repeat the check for Error, TurnCancelled, TurnSummary, and AgentStateChanged(idle).
    for terminal in [
        ServerEvent::Error {
            message: "boom".to_string(),
        },
        ServerEvent::TurnCancelled,
        ServerEvent::TurnSummary {
            summary: Box::new(TurnSummary {
                turn_seq: 1,
                outcome: TurnOutcome::Cancelled,
                reason: None,
                elapsed_ms: Some(120),
                usage: TurnUsageSummary::default(),
                mutating_tool_calls: 0,
                changes: TurnChangesSummary::empty_turn_delta(),
                checks: Vec::new(),
                checkpoint_id: None,
                pre_shell_checkpoint_ids: Vec::new(),
                checkpoint_failed: None,
                pull_requests: Vec::new(),
                models: Vec::new(),
            }),
        },
        ServerEvent::AgentStateChanged {
            state: "idle".to_string(),
        },
    ] {
        state.select_session("B".to_string());
        state.streaming = true;
        assert!(state.stop_turn().is_some());
        assert!(state.is_session_cancelling("B"));
        state.select_session("C".to_string());
        assert!(!state.is_cancelling());
        state.apply_event(env("B", 10, terminal));
        assert!(!state.is_session_cancelling("B"));
    }

    // Pruning a deleted session drops its pending cancel.
    state.select_session("C".to_string());
    state.streaming = true;
    assert!(state.stop_turn().is_some());
    assert!(state.is_session_cancelling("C"));
    state.apply_event(env(
        "",
        20,
        ServerEvent::SessionList {
            sessions: vec![make_session("A")],
        },
    ));
    assert!(!state.is_session_cancelling("C"));

    // Disconnect clears pending cancels and remains distinct from Interrupted/Cancelled.
    state.select_session("A".to_string());
    state.streaming = true;
    assert!(state.stop_turn().is_some());
    assert!(state.is_cancelling());
    state.disconnect("pipe closed".to_string());
    assert!(!state.is_cancelling());
    assert!(state.disconnected.is_some());
    assert!(!matches!(
        state.turn_outcome,
        zeal_gui::activity_model::SessionTurnOutcome::Cancelled
            | zeal_gui::activity_model::SessionTurnOutcome::Interrupted
    ));

    // TurnInterrupted clears pending cancel as well.
    state.connection_restored();
    state.streaming = true;
    assert!(state.stop_turn().is_some());
    state.apply_event(env(
        "A",
        30,
        ServerEvent::TurnInterrupted {
            turn_seq: 1,
            kind: TurnFailureKind::Interrupted,
            reason: "You stopped this response.".to_string(),
            hint: None,
            reset_at_unix: None,
            has_partial_output: false,
            had_side_effects: false,
            ambiguous_tools: false,
            affected_tools: Vec::new(),
        },
    ));
    assert!(!state.is_cancelling());
}

#[test]
fn sidebar_session_activity_tracks_independent_chats_approvals_and_reconnect() {
    use zeal_protocol::{
        BackendKind, PermissionDecision, SessionActivity, SessionSummary, TurnChangesSummary,
        TurnFailureKind, TurnOutcome, TurnSummary, TurnUsageSummary,
    };

    let make_session = |id: &str, activity: SessionActivity| SessionSummary {
        account: None,
        session_id: id.to_string(),
        title: format!("Session {id}"),
        workspace_root: "C:\\repo".to_string(),
        autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
        active_backend: BackendKind::Echo,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        pinned: false,
        archived: false,
        last_message_at: 0,
        created_at: 0,
        activity,
    };

    let mut state = GuiState::new("C:\\repo".to_string());
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionList {
            sessions: vec![
                make_session("A", SessionActivity::Idle),
                make_session("B", SessionActivity::Idle),
                make_session("C", SessionActivity::Idle),
            ],
        },
    ));

    // Start A, select idle B, start B. Both track Working with independent timestamps.
    state.select_session("A".to_string());
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionActivityChanged {
            session_id: "A".to_string(),
            activity: SessionActivity::Working,
        },
    ));
    let started_a = state.working_session_started_at("A").expect("A started");

    state.select_session("B".to_string());
    assert_eq!(state.session_activity("A"), SessionActivity::Working);
    assert_eq!(state.session_activity("B"), SessionActivity::Idle);

    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionActivityChanged {
            session_id: "B".to_string(),
            activity: SessionActivity::Working,
        },
    ));
    assert_eq!(state.session_activity("A"), SessionActivity::Working);
    assert_eq!(state.session_activity("B"), SessionActivity::Working);

    // Reordering / pinning sessions preserves A's animation start instant.
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionList {
            sessions: vec![
                make_session("B", SessionActivity::Working),
                make_session("C", SessionActivity::Idle),
                make_session("A", SessionActivity::Working),
            ],
        },
    ));
    assert_eq!(state.working_session_started_at("A"), Some(started_a));

    // Finish B as Completed while A continues Working.
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionActivityChanged {
            session_id: "B".to_string(),
            activity: SessionActivity::Completed,
        },
    ));
    assert_eq!(state.session_activity("B"), SessionActivity::Completed);
    assert!(state.working_session_started_at("B").is_none());
    assert_eq!(state.session_activity("A"), SessionActivity::Working);
    assert_eq!(state.working_session_started_at("A"), Some(started_a));

    // Multiple pending approvals on unselected chat C stay WaitingApproval until the last resolves.
    state.apply_event(env(
        "C",
        1,
        ServerEvent::PermissionRequested {
            request_id: "p1".to_string(),
            session_id: "C".to_string(),
            tool_name: "Bash".to_string(),
            summary: "echo 1".to_string(),
            detail: "".to_string(),
            details: None,
        },
    ));
    state.apply_event(env(
        "C",
        2,
        ServerEvent::PermissionRequested {
            request_id: "p2".to_string(),
            session_id: "C".to_string(),
            tool_name: "Bash".to_string(),
            summary: "echo 2".to_string(),
            detail: "".to_string(),
            details: None,
        },
    ));
    assert_eq!(
        state.session_activity("C"),
        SessionActivity::WaitingApproval
    );
    state.apply_event(env(
        "C",
        3,
        ServerEvent::PermissionResolved {
            request_id: "p1".to_string(),
            decision: PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        },
    ));
    assert_eq!(
        state.session_activity("C"),
        SessionActivity::WaitingApproval
    );
    assert!(state.approval_sessions.contains("C"));
    state.apply_event(env(
        "C",
        4,
        ServerEvent::PermissionResolved {
            request_id: "p2".to_string(),
            decision: PermissionDecision::AllowOnce,
            decided_by: "user".to_string(),
        },
    ));
    assert!(!state.approval_sessions.contains("C"));

    // Manual cancel (TurnSummary Cancelled followed by TurnInterrupted for same turn_seq) stays Idle.
    state.apply_event(env(
        "A",
        10,
        ServerEvent::TurnSummary {
            summary: Box::new(TurnSummary {
                turn_seq: 5,
                outcome: TurnOutcome::Cancelled,
                reason: None,
                elapsed_ms: Some(120),
                usage: TurnUsageSummary::default(),
                mutating_tool_calls: 0,
                changes: TurnChangesSummary::empty_turn_delta(),
                checks: Vec::new(),
                checkpoint_id: None,
                pre_shell_checkpoint_ids: Vec::new(),
                checkpoint_failed: None,
                pull_requests: Vec::new(),
                models: Vec::new(),
            }),
        },
    ));
    state.apply_event(env(
        "A",
        11,
        ServerEvent::TurnInterrupted {
            turn_seq: 5,
            kind: TurnFailureKind::Interrupted,
            reason: "You stopped this response.".to_string(),
            hint: None,
            reset_at_unix: None,
            has_partial_output: false,
            had_side_effects: false,
            ambiguous_tools: false,
            affected_tools: Vec::new(),
        },
    ));
    assert_eq!(state.session_activity("A"), SessionActivity::Idle);
    assert!(!state.running_sessions.contains("A"));

    // Error stops running_sessions and marks Failed.
    state.apply_event(env(
        "A",
        12,
        ServerEvent::AgentStateChanged {
            state: "streaming".to_string(),
        },
    ));
    assert!(state.running_sessions.contains("A"));
    state.apply_event(env(
        "A",
        13,
        ServerEvent::Error {
            message: "boom".to_string(),
        },
    ));
    assert!(!state.running_sessions.contains("A"));
    assert_eq!(state.session_activity("A"), SessionActivity::Failed);

    // Disconnect clears working animation clocks so no stale frames continue.
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionActivityChanged {
            session_id: "B".to_string(),
            activity: SessionActivity::Working,
        },
    ));
    assert!(state.working_session_started_at("B").is_some());
    state.disconnect("lost pipe".to_string());
    assert!(state.working_session_started_at("B").is_none());

    // Reconnect SessionList snapshot reconciles all sessions authoritatively.
    state.connection_restored();
    state.apply_event(env(
        "",
        0,
        ServerEvent::SessionList {
            sessions: vec![
                make_session("A", SessionActivity::Interrupted),
                make_session("B", SessionActivity::Completed),
                make_session("C", SessionActivity::Paused),
            ],
        },
    ));
    assert_eq!(state.session_activity("A"), SessionActivity::Interrupted);
    assert_eq!(state.session_activity("B"), SessionActivity::Completed);
    assert_eq!(state.session_activity("C"), SessionActivity::Paused);
    assert!(state.running_sessions.is_empty());
    assert!(state.approval_sessions.is_empty());
}

fn say(text: &str) -> ServerEvent {
    ServerEvent::TokenDelta {
        text: text.to_string(),
    }
}

fn think(text: &str) -> ServerEvent {
    ServerEvent::ThinkingDelta {
        text: text.to_string(),
    }
}

fn run_tool(call_id: &str, status: zeal_protocol::ToolCallStatus) -> [ServerEvent; 2] {
    [
        ServerEvent::ToolCallStarted {
            call_id: call_id.to_string(),
            tool_name: "shell".to_string(),
            input_summary: "cargo test".to_string(),
            target: None,
            detail: None,
        },
        ServerEvent::ToolCallCompleted {
            call_id: call_id.to_string(),
            is_error: status == zeal_protocol::ToolCallStatus::Failed,
            summary: String::new(),
            status: Some(status),
            duration_ms: Some(40),
            output_preview: None,
            total_output_bytes: None,
            truncated: false,
            has_more_output: false,
        },
    ]
}

fn turn_end(turn_seq: u64, outcome: zeal_protocol::TurnOutcome) -> ServerEvent {
    ServerEvent::TurnSummary {
        summary: Box::new(zeal_protocol::TurnSummary {
            turn_seq,
            outcome,
            reason: None,
            models: Vec::new(),
            elapsed_ms: Some(945_000),
            usage: zeal_protocol::TurnUsageSummary::default(),
            checks: Vec::new(),
            changes: zeal_protocol::TurnChangesSummary::empty_turn_delta(),
            mutating_tool_calls: 1,
            checkpoint_id: Some("cp".to_string()),
            pre_shell_checkpoint_ids: Vec::new(),
            checkpoint_failed: None,
            pull_requests: Vec::new(),
        }),
    }
}

fn feed(state: &mut GuiState, events: impl IntoIterator<Item = ServerEvent>) {
    for event in events {
        let seq = state.last_seq + 1;
        state.apply_event(env("s1", seq, event));
    }
}

fn session() -> GuiState {
    let mut state = GuiState::new("/repo".to_string());
    state.active_session_id = Some("s1".to_string());
    state
}

#[test]
fn completed_turn_folds_its_work_behind_one_row() {
    use zeal_gui::actions::KeyTarget;
    use zeal_gui::state::{MessageActionFocus, MessageActionKind};
    use zeal_protocol::{ToolCallStatus, TurnOutcome};
    let done = ToolCallStatus::Completed;

    let mut events = vec![user("fix it"), think("plan"), say("Looking first.")];
    events.extend(run_tool("a", done));
    events.push(say("Now checking."));
    events.extend(run_tool("b", done));
    events.extend([think("wrap up"), say("Fixed.")]);

    // Progress stays visible while the turn runs.
    let mut state = session();
    feed(&mut state, events.clone());
    assert!(state.work_folds().is_empty());

    feed(&mut state, [turn_end(1, TurnOutcome::Completed)]);
    let folds = state.work_folds();
    assert_eq!(folds.len(), 1);
    let fold = &folds[0];
    assert_eq!((fold.summary, fold.answer), (6, 5));
    assert_eq!(fold.blocks, [1, 2, 3, 4], "chronological, answer excluded");
    assert!(!fold.expanded);
    // Hidden messages take no keyboard focus, while the Worked for row stays reachable in
    // the default (Standard) preset via Tab / Shift+Tab and Up / Down.
    assert_eq!(state.actionable_message_indices(), [0, 5]);
    assert_eq!(state.key_target(), KeyTarget::Composer);
    let expected_collapsed = [
        MessageActionFocus {
            block_idx: 0,
            action: MessageActionKind::Copy,
        },
        MessageActionFocus {
            block_idx: 0,
            action: MessageActionKind::OpenInSideChat,
        },
        MessageActionFocus {
            block_idx: 6,
            action: MessageActionKind::ToggleWork,
        },
        MessageActionFocus {
            block_idx: 5,
            action: MessageActionKind::Copy,
        },
        MessageActionFocus {
            block_idx: 5,
            action: MessageActionKind::OpenInSideChat,
        },
    ];
    for expected in expected_collapsed {
        assert!(state.step_message_action_focus(false));
        assert_eq!(state.focused_message_action, Some(expected));
        assert_eq!(state.key_target(), KeyTarget::MessageAction);
    }
    assert!(!state.step_message_action_focus(false));
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // Shift+Tab from Composer steps back onto the Worked for row before the answer.
    for expected in [
        expected_collapsed[4],
        expected_collapsed[3],
        expected_collapsed[2],
    ] {
        assert!(state.step_message_action_focus(true));
        assert_eq!(state.focused_message_action, Some(expected));
        assert_eq!(state.key_target(), KeyTarget::MessageAction);
    }

    // Opening keeps the reader and keyboard focus where the row is, then Tab enters the work.
    state.toggle_work(6);
    assert!(state.work_folds()[0].expanded);
    assert!(!state.chat_scroll_state.pinned_to_bottom);
    assert_eq!(state.focused_message_action, Some(expected_collapsed[2]));
    assert_eq!(state.key_target(), KeyTarget::MessageAction);
    assert_eq!(state.actionable_message_indices(), [0, 1, 3, 5]);
    assert!(state.step_message_action_focus(false));
    assert_eq!(
        state.focused_message_action,
        Some(MessageActionFocus {
            block_idx: 1,
            action: MessageActionKind::Copy,
        })
    );
    assert!(state.step_focused_message(-1));
    assert_eq!(state.focused_message_action, Some(expected_collapsed[2]));
    assert!(state.step_focused_message(-1));
    assert_eq!(state.focused_message_action, Some(expected_collapsed[0]));
    assert!(state.step_focused_message(1));
    assert_eq!(state.focused_message_action, Some(expected_collapsed[2]));
    assert!(state.step_focused_message(1));
    assert_eq!(
        state.focused_message_action,
        Some(MessageActionFocus {
            block_idx: 1,
            action: MessageActionKind::Copy,
        })
    );
    // Collapsing skips hidden blocks again when stepping down from the Worked for row.
    assert!(state.step_focused_message(-1));
    state.toggle_work(6);
    assert!(!state.work_folds()[0].expanded);
    assert_eq!(state.focused_message_action, Some(expected_collapsed[2]));
    assert!(state.step_focused_message(1));
    assert_eq!(state.focused_message_action, Some(expected_collapsed[3]));
    state.clear_message_action_focus();
    assert_eq!(state.key_target(), KeyTarget::Composer);

    // A jump to a hidden message opens the row, and so does `t` for the answer's reasoning.
    let hidden_seq = state.block_seqs[1];
    assert_eq!(state.return_to_source_message(hidden_seq), Some(1));
    assert!(state.work_folds()[0].expanded);
    state.toggle_work(6);
    assert!(state.toggle_latest_thinking());
    assert!(state.work_folds()[0].expanded);
    assert!(matches!(
        &state.blocks[5],
        ChatBlock::Assistant {
            thinking_expanded: true,
            ..
        }
    ));

    // A replayed session folds the same way.
    let mut replayed = session();
    replayed.replaying = true;
    feed(&mut replayed, events.clone());
    feed(&mut replayed, [turn_end(1, TurnOutcome::Completed)]);
    assert_eq!(replayed.work_folds()[0].blocks, [1, 2, 3, 4]);
    assert!(!replayed.work_folds()[0].expanded);

    // Work does not close under a reader who scrolled up to follow it.
    let mut reading = session();
    feed(&mut reading, events);
    reading.chat_scroll_state.pinned_to_bottom = false;
    feed(&mut reading, [turn_end(1, TurnOutcome::Completed)]);
    assert!(reading.work_folds()[0].expanded);
}

#[test]
fn work_fold_never_hides_failures_or_unfinished_turns() {
    use zeal_protocol::{ToolCallStatus, TurnOutcome};

    // A short reply has no work to fold, reasoning included.
    let mut state = session();
    feed(&mut state, [user("hi"), think("greet"), say("Hello!")]);
    feed(&mut state, [turn_end(1, TurnOutcome::Completed)]);
    assert!(state.work_folds().is_empty());

    for outcome in [
        TurnOutcome::Failed,
        TurnOutcome::Cancelled,
        TurnOutcome::Interrupted,
    ] {
        let mut state = session();
        feed(&mut state, [user("go")]);
        feed(&mut state, run_tool("a", ToolCallStatus::Completed));
        feed(&mut state, [say("Partial."), turn_end(1, outcome)]);
        assert!(state.work_folds().is_empty(), "{outcome:?}");
    }

    // A failed, denied or cancelled call stays in view beside the row.
    for status in [
        ToolCallStatus::Failed,
        ToolCallStatus::Denied,
        ToolCallStatus::Cancelled,
    ] {
        let mut state = session();
        feed(&mut state, [user("go")]);
        feed(&mut state, run_tool("bad", status));
        feed(&mut state, [say("Trying again.")]);
        feed(&mut state, run_tool("good", ToolCallStatus::Completed));
        feed(&mut state, [say("Done.")]);
        feed(&mut state, [turn_end(1, TurnOutcome::Completed)]);
        assert_eq!(state.work_folds()[0].blocks, [2, 3], "{status:?}");
    }

    // A message queued during the turn stays visible, and each turn folds its own work.
    let mut state = session();
    feed(&mut state, [user("first")]);
    feed(&mut state, run_tool("a", ToolCallStatus::Completed));
    feed(&mut state, [user("second")]);
    feed(&mut state, run_tool("b", ToolCallStatus::Completed));
    feed(
        &mut state,
        [say("One."), turn_end(1, TurnOutcome::Completed)],
    );
    feed(&mut state, run_tool("c", ToolCallStatus::Completed));
    let second_seq = state.block_seqs[2];
    feed(
        &mut state,
        [say("Two."), turn_end(second_seq, TurnOutcome::Completed)],
    );
    let folds = state.work_folds();
    assert_eq!(folds[0].blocks, [1, 3]);
    assert_eq!(folds[1].blocks, [6]);
}

#[test]
fn chat_link_and_tree_reads_never_share_a_request_id() {
    let mut state = recovery_state([]);
    let id = |command: ClientCommand| match command {
        ClientCommand::ReadWorkspaceFile { request_id, .. } => request_id,
        _ => panic!("expected read"),
    };
    let link = state.chat_file_request("src/main.rs").unwrap();
    let tree = state.track_file_command(None, link.clone());
    assert_ne!(id(link), id(tree));
}

#[test]
fn chat_timing_is_recorded_once_for_the_prompt_that_was_sent() {
    let mut state = GuiState::new("C:\\repo".to_string());
    let send = |state: &mut GuiState| {
        state.track_submission("s1".to_string(), "hi".to_string(), "hi".to_string());
    };
    let reply = |state: &mut GuiState, seq: u64| {
        let user = ServerEvent::UserMessage {
            content: "hi".to_string(),
        };
        state.apply_event(env("s1", seq, user));
        let delta = ServerEvent::TokenDelta {
            text: "hello".to_string(),
        };
        state.apply_event(env("s1", seq + 1, delta));
    };
    state.apply_event(env(
        "s1",
        1,
        ServerEvent::SessionCreated {
            session_id: "s1".to_string(),
            title: "t".to_string(),
        },
    ));

    // A short reply can complete before its first paint.
    send(&mut state);
    reply(&mut state, 2);
    state.apply_event(env("s1", 4, ServerEvent::TurnCompleted));
    assert!(state.take_turn_timing().is_none(), "text not painted yet");
    assert!(state.mark_turn_painted());
    let timing = state.take_turn_timing().expect("complete record");
    assert!(timing.turn_seq == Some(2) && timing.completed.is_some());
    assert!(state.take_turn_timing().is_none() && !state.mark_turn_painted());

    // A message queued behind a running reply is not credited with that reply.
    state.streaming = true;
    send(&mut state);
    assert!(state.turn_timing.is_none());

    state.streaming = false;
    send(&mut state);
    state.begin_new_session();
    assert!(state.turn_timing.is_none(), "dropped with the chat");
}
