use zeal_core::{ProviderId, provider_rows};
use zeal_gui::actions::{
    InputFocus, KeyTarget, PendingConfirmation, apply_palette_action, commands_for_session,
};
use zeal_gui::palette::{PaletteAction, build_palette_items};
use zeal_gui::projects::{FolderStatus, probe_folder};
use zeal_gui::right_pane::RightPaneTab;
use zeal_gui::settings_model::{
    HeatmapGrid, HistoryDeletion, NAV_LABEL_FONT_SIZE, NAV_RAIL_MAX_WIDTH, NAV_RAIL_MIN_WIDTH,
    NewSkillForm, NewTabChoice, OriginList, SettingsFocus, SettingsSection, TomlEditError,
    can_edit_skill, check_origin_entry, editor_lines, export_usage_csv, export_usage_json,
    github_account_matches_filter, github_setting_matches_filter, hook_stage_matches_filter,
    mcp_matches_filter, nav_rail_width, nav_scroll_child_index, next_zoom, plugin_matches_filter,
    raw_match_query, set_toml_value, skill_matches_filter, step_value, validate_skill_markdown,
    weekday_from_iso,
};
use zeal_gui::shortcuts::{Movement, ShortcutAction};
use zeal_gui::state::{ChatBlock, GuiState};
use zeal_gui::theme::{SurfaceStyle, ThemeMode, ThemePreference, ThemeTokens, UiDensity};
use zeal_protocol::BackendAvailability;
use zeal_protocol::{
    ApiKeySource, AuditLogEntry, AutonomyMode, BackendKind, ClientCommand, DailyActivityBucket,
    DetectedBrowser, DiskUsageReport, EventEnvelope, ExtensionScope, KeptWorktree, LlmProviderKind,
    McpServerInfo, McpServerState, MemoryChange, MemoryEntry, MemoryProvenance, MemoryScope,
    NamedCount, PermissionDecision, PluginInfo, ProfileStats, ProviderKeyStatus, SecretText,
    ServerEvent, SessionSummary, SkillInfo, SkillState, UsageRow, WorkspaceRef,
    WorkspaceTrustState, WorktreeLocation,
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

/// Builds `count` consecutive daily buckets ending on Thursday 2026-12-24.
fn make_buckets(count: usize) -> Vec<DailyActivityBucket> {
    let mut date = (2026_u32, 12_u32, 24_u32);
    let mut days = Vec::with_capacity(count);
    for idx in 0..count {
        days.push(DailyActivityBucket {
            day: format!("{:04}-{:02}-{:02}", date.0, date.1, date.2),
            total_tokens: ((idx as u64) + 1) * 1000,
            turn_count: (idx as u64 % 7) + 1,
            session_count: 1 + (idx as u32 % 3),
            top_backend: Some("claude".to_string()),
            intensity: ((idx % 6) as u8), // intentionally includes 5 to verify clamping to 0..=4
        });
        date = match date {
            (year, 1, 1) => (year - 1, 12, 31),
            (year, month, 1) => {
                let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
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
    days
}

fn sample_stats(count: usize) -> ProfileStats {
    ProfileStats {
        days: count as u32,
        total_tokens: 1_500_000,
        total_turns: 42,
        total_cost_micros: Some(2_340_000),
        streak_days: 7,
        daily_heatmap: make_buckets(count),
        by_backend: vec![UsageRow {
            backend: BackendKind::Claude,
            provider: Some("anthropic".to_string()),
            model: None,
            turns: 20,
            incomplete_turns: 0,
            has_gaps: false,
            input_tokens: Some(900_000),
            cached_tokens: Some(100_000),
            output_tokens: Some(200_000),
            cost_micros: Some(1_500_000),
        }],
        by_model: vec![UsageRow {
            backend: BackendKind::Native,
            provider: Some("anthropic".to_string()),
            model: Some("claude-sonnet-4".to_string()),
            turns: 12,
            incomplete_turns: 0,
            has_gaps: false,
            input_tokens: Some(300_000),
            cached_tokens: Some(50_000),
            output_tokens: Some(100_000),
            cost_micros: Some(840_000),
        }],
        skill_calls: 15,
        subagent_calls: 9,
        mcp_calls: 31,
        top_skills: vec![NamedCount {
            name: "deploy".to_string(),
            count: 10,
        }],
        top_mcp: vec![NamedCount {
            name: "github/list_prs".to_string(),
            count: 18,
        }],
    }
}

#[test]
fn heatmap_grid_builds_7x13_calendar_and_filters_clicked_day() {
    // 90 consecutive days ending Thursday 2026-12-24 start on Saturday 2026-09-26.
    assert_eq!(weekday_from_iso("2026-09-26"), Some(5)); // Saturday
    assert_eq!(weekday_from_iso("2026-12-24"), Some(3)); // Thursday
    assert_eq!(weekday_from_iso("2024-02-29"), Some(3)); // Leap Thursday
    assert_eq!(weekday_from_iso("2025-02-29"), None); // Non-leap invalid
    assert_eq!(weekday_from_iso("bad-date"), None);

    let buckets = make_buckets(90);
    let grid = HeatmapGrid::from_buckets(&buckets);
    assert!(
        grid.weeks.len() >= 13,
        "expected at least 13 week columns, got {}",
        grid.weeks.len()
    );

    // First week starts on Saturday (row 5), so Mon..Fri (0..5) must be empty.
    let first_non_empty_week = grid
        .weeks
        .iter()
        .position(|w| w.iter().any(Option::is_some))
        .expect("has populated weeks");
    for (row, cell) in grid.weeks[first_non_empty_week].iter().enumerate().take(5) {
        assert!(cell.is_none(), "row {row} before Saturday must be None");
    }
    assert_eq!(
        grid.weeks[first_non_empty_week][5]
            .as_ref()
            .map(|b| b.day.as_str()),
        Some("2026-09-26")
    );
    assert_eq!(
        grid.weeks[first_non_empty_week][6]
            .as_ref()
            .map(|b| b.day.as_str()),
        Some("2026-09-27")
    );

    // Last week ends on Thursday (row 3), so Fri..Sun (4..7) must be empty.
    let last_week = grid.weeks.last().expect("last week");
    assert_eq!(
        last_week[3].as_ref().map(|b| b.day.as_str()),
        Some("2026-12-24")
    );
    for (row, cell) in last_week.iter().enumerate().skip(4) {
        assert!(cell.is_none(), "row {row} after Thursday must be None");
    }

    // All placed buckets have exact weekday placement and intensity clamped to 0..=4.
    let mut placed_count = 0usize;
    for week in &grid.weeks {
        for (row, cell) in week.iter().enumerate() {
            if let Some(bucket) = cell {
                placed_count += 1;
                assert_eq!(weekday_from_iso(&bucket.day), Some(row));
                assert!(
                    bucket.intensity <= 4,
                    "intensity {} exceeded 4",
                    bucket.intensity
                );
            }
        }
    }
    assert_eq!(placed_count, 90);

    // Short range (7d) and empty buckets still yield at least 13 columns.
    assert!(HeatmapGrid::from_buckets(&make_buckets(7)).weeks.len() >= 13);
    assert!(HeatmapGrid::from_buckets(&[]).weeks.len() >= 13);

    // Clicking a day selects its breakdown; clicking again toggles it off.
    let mut state = GuiState::new("E:\\repo".to_string());
    state.apply_event(global_env(ServerEvent::ProfileStatsReport {
        stats: sample_stats(90),
    }));
    state.settings.select_heatmap_day("2026-12-24".to_string());
    assert_eq!(
        state.settings.selected_day_bucket().map(|b| b.day.as_str()),
        Some("2026-12-24")
    );
    state.settings.select_heatmap_day("2026-12-24".to_string());
    assert!(state.settings.selected_day_bucket().is_none());
}

#[test]
fn settings_reloaded_updates_gui_theme_and_surface_live() {
    let mut state = GuiState::new("E:\\repo".to_string());
    assert_eq!(state.theme_mode, ThemeMode::Dark);
    assert_eq!(state.surface_style, SurfaceStyle::Solid);

    // SettingsReloaded is global and applies even with no active session.
    let raw = r##"
[appearance]
theme_mode = "light"
surface_style = "frosted"
accent_color = "#4c8bf5"
ui_font_size = 16
mono_font_size = 15
density = "compact"
reduced_motion = true
"##;
    state.apply_event(global_env(ServerEvent::SettingsReloaded {
        raw_toml: SecretText::new(raw.to_string()),
        sha256: "sha-1".to_string(),
        provider_keys: vec![],
        available_backends: Vec::new(),
        restart_required: vec![],
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));

    assert_eq!(state.theme_preference, ThemePreference::Light);
    assert_eq!(state.theme_mode, ThemeMode::Light);
    assert_eq!(state.surface_style, SurfaceStyle::Frosted);
    assert_eq!(state.appearance.accent_color, "#4c8bf5");
    assert_eq!(state.appearance.ui_font_size, 16);
    assert_eq!(state.appearance.mono_font_size, 15);
    assert_eq!(state.appearance.density, UiDensity::Compact);
    assert!(state.appearance.reduced_motion);

    let tokens = state.resolved_theme_tokens();
    assert_eq!(tokens.accent, 0x4C8BF5FF);
    assert_ne!(
        tokens.accent,
        ThemeTokens::for_mode(ThemeMode::Light, SurfaceStyle::Frosted).accent
    );

    // System theme tracks OS dark/light polarity live.
    let system_raw = r#"
[appearance]
theme_mode = "system"
surface_style = "solid"
"#;
    state.apply_event(global_env(ServerEvent::SettingsReloaded {
        raw_toml: SecretText::new(system_raw.to_string()),
        sha256: "sha-2".to_string(),
        provider_keys: vec![],
        available_backends: Vec::new(),
        restart_required: vec![],
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));
    assert_eq!(state.theme_preference, ThemePreference::System);
    state.set_system_dark(true);
    assert_eq!(state.theme_mode, ThemeMode::Dark);
    state.set_system_dark(false);
    assert_eq!(state.theme_mode, ThemeMode::Light);
}

#[test]
fn usage_export_produces_valid_csv_and_json() {
    let rows = vec![
        UsageRow {
            backend: BackendKind::Native,
            provider: Some("anthropic".to_string()),
            model: Some("claude-sonnet-4".to_string()),
            turns: 10,
            incomplete_turns: 1,
            has_gaps: false,
            input_tokens: Some(12_000),
            cached_tokens: Some(3_000),
            output_tokens: Some(4_500),
            cost_micros: Some(1_250_000),
        },
        UsageRow {
            backend: BackendKind::Acp,
            provider: Some("=CMD|' /C calc'!A0".to_string()),
            model: Some("+evil,\"quoted\"\nline".to_string()),
            turns: 2,
            incomplete_turns: 0,
            has_gaps: true,
            input_tokens: None,
            cached_tokens: None,
            output_tokens: None,
            cost_micros: None,
        },
        UsageRow {
            backend: BackendKind::Codex,
            provider: Some("-2+3".to_string()),
            model: Some("@SUM(A1:A2)".to_string()),
            turns: 3,
            incomplete_turns: 0,
            has_gaps: false,
            input_tokens: Some(500),
            cached_tokens: None,
            output_tokens: Some(250),
            cost_micros: Some(50_000),
        },
    ];

    let csv = export_usage_csv(&rows);
    let lines: Vec<&str> = csv.lines().collect();
    assert!(lines[0].starts_with("backend,provider,model,turns,"));
    assert!(csv.contains("native,anthropic,claude-sonnet-4,10,1,false,12000,3000,4500,1.25"));
    // Formula-leading cells are prefixed with '\'' and properly quoted.
    assert!(csv.contains("\"'=CMD|' /C calc'!A0\""));
    assert!(csv.contains("\"'+evil,\"\"quoted\"\"\nline\""));
    assert!(csv.contains("\"'-2+3\""));
    assert!(csv.contains("\"'@SUM(A1:A2)\""));

    let json = export_usage_json(&rows);
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    let arr = parsed.as_array().expect("JSON array");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["model"], "claude-sonnet-4");
    assert_eq!(arr[1]["provider"], "=CMD|' /C calc'!A0");
    assert_eq!(arr[2]["model"], "@SUM(A1:A2)");
}

#[test]
fn opening_settings_sections_dispatches_expected_commands() {
    let mut state = GuiState::new("E:\\workspace\\zeal".to_string());
    state.select_session("sess-1".to_string());

    for (query, page, row) in [
        ("Models & Keys", SettingsSection::Models, None),
        ("keybindings", SettingsSection::Keybindings, None),
        ("browser", SettingsSection::BrowserPreview, None),
        ("agents", SettingsSection::Agents, None),
        ("profile", SettingsSection::Profile, None),
        ("hex", SettingsSection::Appearance, Some("Accent color")),
        (
            "task errors",
            SettingsSection::Notifications,
            Some("Errors and failures"),
        ),
        (
            "idle timeout",
            SettingsSection::General,
            Some("Daemon idle shutdown"),
        ),
        ("history", SettingsSection::History, None),
        ("git", SettingsSection::GitWorktrees, None),
        ("data", SettingsSection::DataStorage, None),
        (
            "reduce motion",
            SettingsSection::Appearance,
            Some("Reduced motion"),
        ),
        (
            "headless",
            SettingsSection::BrowserPreview,
            Some("Browser window"),
        ),
        (
            "check for updates",
            SettingsSection::About,
            Some("Check for updates"),
        ),
        (
            "clear browser profile",
            SettingsSection::History,
            Some("Clear browser profile"),
        ),
        (
            "default model",
            SettingsSection::Agents,
            Some("Default model"),
        ),
        (
            "open changed files",
            SettingsSection::FilesDiffs,
            Some("Open changed files"),
        ),
        (
            "scrollback limit",
            SettingsSection::Terminal,
            Some("Scrollback limit"),
        ),
        (
            "privacy mode",
            SettingsSection::Privacy,
            Some("Privacy mode"),
        ),
        (
            "write repositories",
            SettingsSection::GitHub,
            Some("Write repositories"),
        ),
        (
            "lifecycle stages",
            SettingsSection::Hooks,
            Some("Lifecycle stages"),
        ),
    ] {
        assert_eq!(SettingsSection::results(query)[0], (page, row));
    }
    assert!(SettingsSection::results("secret-value-123").is_empty());
    assert_eq!(SettingsSection::ALL.len(), 25);
    assert_eq!(SettingsSection::BrowserPreview.label(), "Browsing");
    assert!(SettingsSection::About.matches_query("update version"));
    assert!(!SettingsSection::General.matches_query("update"));
    assert_eq!(
        SettingsSection::results("check for new versions")[0],
        (SettingsSection::About, Some("Check for new versions"))
    );

    let profile_cmds = state.open_settings(SettingsSection::Profile);
    assert!(state.settings.open);
    assert!(
        profile_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::GetProfileStats { days: 180 }))
    );
    assert!(
        profile_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::GetSettings))
    );

    let skills_cmds = state.select_settings_section(SettingsSection::SkillsHub);
    assert!(skills_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::ListExtensions { session_id } if session_id == "sess-1"
    )));

    let perm_cmds = state.select_settings_section(SettingsSection::Permissions);
    assert!(perm_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::GetAuditLog {
            session_id: None,
            ..
        }
    )));

    let storage_cmds = state.select_settings_section(SettingsSection::DataStorage);
    assert!(storage_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::GetDiskUsage { workspace_root } if workspace_root == "E:\\workspace\\zeal"
    )));

    let mem_cmds = state.select_settings_section(SettingsSection::ContextMemory);
    assert!(mem_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::ListMemories { session_id, query: None } if session_id == "sess-1"
    )));

    let agent_cmds = state.select_settings_section(SettingsSection::Agents);
    assert!(
        agent_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::CheckProviderHealth))
    );

    let models_cmds = state.select_settings_section(SettingsSection::Models);
    assert!(
        models_cmds
            .iter()
            .any(|c| matches!(c, ClientCommand::CheckProviderHealth))
    );

    let history_cmds = state.select_settings_section(SettingsSection::History);
    assert!(history_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::GetBrowserInfo { workspace_root: Some(root) } if root == "E:\\workspace\\zeal"
    )));

    assert!(!state.settings.is_detail_expanded("mcp:0:demo"));
    state.settings.toggle_detail("mcp:0:demo");
    assert!(state.settings.is_detail_expanded("mcp:0:demo"));
    state.settings.toggle_detail("mcp:0:demo");
    assert!(!state.settings.is_detail_expanded("mcp:0:demo"));

    let usage_cmds = state.select_settings_section(SettingsSection::Usage);
    assert!(usage_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::GetUsage {
            session_id: None,
            ..
        }
    )));

    let browser_cmds = state.select_settings_section(SettingsSection::BrowserPreview);
    assert!(browser_cmds.iter().any(|c| matches!(
        c,
        ClientCommand::GetBrowserInfo { workspace_root: Some(root) } if root == "E:\\workspace\\zeal"
    )));

    for section in [SettingsSection::Projects, SettingsSection::ArchivedChats] {
        assert!(
            state
                .select_settings_section(section)
                .iter()
                .any(|c| matches!(c, ClientCommand::ListSessions))
        );
    }

    // Command Palette exposes Open Settings and dispatches it cleanly.
    state.close_settings_force();
    let palette_items = build_palette_items(&[], &[]);
    assert!(
        palette_items
            .iter()
            .any(|item| item.action == PaletteAction::OpenSettings)
    );
    let dispatch = apply_palette_action(&mut state, PaletteAction::OpenSettings, 24, 80);
    assert!(state.settings.open);
    assert!(!dispatch.commands.is_empty());
}

#[test]
fn skill_frontmatter_validation_and_new_skill_form() {
    let valid_md = "---\nname: rust-checks\ndescription: Run fmt, clippy, and tests\n---\n\nAlways check clippy.\n";
    let res = validate_skill_markdown(Some("rust-checks"), valid_md);
    assert!(res.valid, "errors: {:?}", res.errors);
    assert_eq!(res.parsed_name.as_deref(), Some("rust-checks"));
    assert_eq!(
        res.parsed_description.as_deref(),
        Some("Run fmt, clippy, and tests")
    );

    // CRLF + folded YAML description is accepted.
    let folded_crlf = "---\r\nname: folded_skill\r\ndescription: >-\r\n  First line\r\n  second line\r\n---\r\nBody\r\n";
    let res_folded = validate_skill_markdown(Some("folded_skill"), folded_crlf);
    assert!(res_folded.valid, "errors: {:?}", res_folded.errors);
    assert_eq!(
        res_folded.parsed_description.as_deref(),
        Some("First line second line")
    );

    // Missing frontmatter, bad name, traversal, Windows device name, name mismatch are rejected.
    assert!(!validate_skill_markdown(None, "# No frontmatter").valid);
    assert!(
        !validate_skill_markdown(
            Some("../evil"),
            "---\nname: ../evil\ndescription: bad\n---\nbody"
        )
        .valid
    );
    assert!(
        !validate_skill_markdown(Some("nul"), "---\nname: nul\ndescription: bad\n---\nbody").valid
    );
    assert!(
        !validate_skill_markdown(
            Some("expected-name"),
            "---\nname: other-name\ndescription: desc\n---\nbody"
        )
        .valid
    );

    // Only global skills are editable; plugin and project skills are read-only.
    assert!(can_edit_skill(ExtensionScope::Global));
    assert!(!can_edit_skill(ExtensionScope::Plugin));
    assert!(!can_edit_skill(ExtensionScope::Project));

    // New Skill form renders valid markdown and builds SaveSkill command.
    let mut form = NewSkillForm::default();
    assert!(form.build_save_command().is_err());
    form.name = "my-skill".to_string();
    form.description = "Helpful workflow".to_string();
    form.body = "Step 1: inspect tests.".to_string();
    let cmd = form.build_save_command().expect("valid new skill");
    match cmd {
        ClientCommand::SaveSkill {
            name,
            content,
            expected_sha256,
        } => {
            assert_eq!(expected_sha256, None, "a new skill replaces nothing");
            assert_eq!(name, "my-skill");
            let check = validate_skill_markdown(Some(&name), content.expose());
            assert!(check.valid, "{:?}", check.errors);
        }
        other => panic!("unexpected command: {other:?}"),
    }
}

#[test]
fn toml_line_editor_preserves_comments_order_unknown_keys_and_refuses_unsafe() {
    // 1. Missing table appends cleanly while keeping comments & unknown keys.
    let base = "# top comment\n[custom]\nunknown_key = 42\n";
    let updated = set_toml_value(base, "appearance", "theme_mode", "\"light\"")
        .expect("append missing table");
    assert!(updated.contains("# top comment"));
    assert!(updated.contains("unknown_key = 42"));
    assert!(updated.contains("[appearance]\ntheme_mode = \"light\""));

    // 2. Missing key in existing table inserts inside that table preserving order.
    let with_table = "# header\n[appearance]\n# comment inside\nsurface_style = \"solid\"\n\n[logging]\nlevel = \"info\"\n";
    let added = set_toml_value(with_table, "appearance", "density", "\"compact\"")
        .expect("insert missing key");
    let app_pos = added.find("[appearance]").expect("appearance");
    let den_pos = added.find("density = \"compact\"").expect("density");
    let log_pos = added.find("[logging]").expect("logging");
    assert!(app_pos < den_pos && den_pos < log_pos);
    assert!(added.contains("# comment inside"));

    // 3. Commented key is left intact and an active key is added.
    let commented = "[appearance]\n# theme_mode = \"light\"\nsurface_style = \"solid\"\n";
    let with_active = set_toml_value(commented, "appearance", "theme_mode", "\"dark\"")
        .expect("keep commented key");
    assert!(with_active.contains("# theme_mode = \"light\""));
    assert!(with_active.contains("\ntheme_mode = \"dark\""));

    // 4. Trailing comment preserved, including when string literal contains '#'.
    let trailing =
        "[appearance]\naccent_color = \"#4cc09d\" # my teal\ntheme_mode = \"dark\"   # keep\n";
    let edited_accent = set_toml_value(trailing, "appearance", "accent_color", "\"#ff00aa\"")
        .expect("preserve trailing comment");
    assert!(edited_accent.contains("accent_color = \"#ff00aa\" # my teal"));
    assert!(edited_accent.contains("theme_mode = \"dark\"   # keep"));

    // 5. CRLF line endings preserved.
    let crlf = "# note\r\n[appearance]\r\ntheme_mode = \"dark\" # trailing\r\n";
    let crlf_edited =
        set_toml_value(crlf, "appearance", "theme_mode", "\"light\"").expect("preserve crlf");
    assert_eq!(
        crlf_edited,
        "# note\r\n[appearance]\r\ntheme_mode = \"light\" # trailing\r\n"
    );
    let crlf_added =
        set_toml_value(crlf, "appearance", "reduced_motion", "true").expect("append with crlf");
    assert!(crlf_added.contains("reduced_motion = true\r\n"));

    // 6. Inline table -> refuse safely and point to raw editor.
    let inline = "appearance = { theme_mode = \"dark\", density = \"comfortable\" }\n";
    let err = set_toml_value(inline, "appearance", "theme_mode", "\"light\"")
        .expect_err("must refuse inline table");
    let TomlEditError::UnsafeToEdit(msg) = err;
    assert!(msg.to_lowercase().contains("raw"));

    // 7. Dotted key -> refuse safely and point to raw editor.
    let dotted = "appearance.theme_mode = \"dark\"\n";
    let err = set_toml_value(dotted, "appearance", "theme_mode", "\"light\"")
        .expect_err("must refuse dotted key");
    let TomlEditError::UnsafeToEdit(msg) = err;
    assert!(msg.to_lowercase().contains("raw"));

    // 8. Multi-line value -> refuse safely.
    let multiline = "[appearance]\ntheme_mode = \"\"\"\ndark\n\"\"\"\n";
    assert!(set_toml_value(multiline, "appearance", "theme_mode", "\"light\"").is_err());

    // 9. Broken TOML -> refuse safely.
    let broken = "[appearance\ntheme_mode = \"dark\"\n";
    assert!(set_toml_value(broken, "appearance", "theme_mode", "\"light\"").is_err());

    // 10. Permissions default_mode inline-tagged AutonomyMode parses cleanly into ZealConfig.
    let perms = set_toml_value(
        "",
        "permissions",
        "default_mode",
        "{ type = \"auto_workspace\" }",
    )
    .expect("set permissions.default_mode");
    let parsed_cfg: zeal_core::ZealConfig = toml::from_str(&perms).expect("valid ZealConfig");
    assert_eq!(
        parsed_cfg.permissions.default_mode,
        zeal_protocol::AutonomyMode::AutoWorkspace
    );
}

#[test]
fn settings_concurrency_unsaved_edits_rejection_and_disconnect() {
    let mut state = GuiState::new("E:\\repo".to_string());
    let _ = state.open_settings(SettingsSection::General);
    state.apply_event(global_env(ServerEvent::SettingsSnapshot {
        raw_toml: SecretText::new("[logging]\nlevel = \"info\"\n".to_string()),
        sha256: "hash-1".to_string(),
        provider_keys: vec![],
        available_backends: Vec::new(),
        restart_required: vec![],
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));

    state.settings.open_raw_editor();
    state
        .settings
        .edit_raw_editor(|buf| buf.push_str("# draft\n"));
    assert!(state.settings.has_unsaved_changes());

    // Saving uses expected_sha256 from the opened snapshot.
    let save_cmd = state
        .settings
        .build_save_raw_editor_command()
        .expect("save cmd");
    match save_cmd {
        ClientCommand::UpdateSettings {
            raw_toml,
            expected_sha256,
        } => {
            assert_eq!(expected_sha256.as_deref(), Some("hash-1"));
            assert!(raw_toml.expose().contains("# draft"));
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(state.settings.saving_config);

    // Another client reloads settings with a new hash -> unsaved edits MUST NOT be overwritten!
    state.apply_event(global_env(ServerEvent::SettingsReloaded {
        raw_toml: SecretText::new("[logging]\nlevel = \"debug\"\n".to_string()),
        sha256: "hash-2".to_string(),
        provider_keys: vec![],
        available_backends: Vec::new(),
        restart_required: vec!["logging.level".to_string()],
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));
    assert!(!state.settings.saving_config);
    assert!(state.settings.raw_editor_outdated);
    assert!(state.settings.raw_editor_text().contains("# draft"));

    // CommandRejected clears every in-flight saving flag.
    state.settings.saving_config = true;
    state.settings.saving_skill = true;
    state.settings.saving_api_key = true;
    state.settings.cleaning_worktrees = true;
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "stale sha256".to_string(),
    }));
    assert!(!state.settings.saving_config);
    assert!(!state.settings.saving_skill);
    assert!(!state.settings.saving_api_key);
    assert!(!state.settings.cleaning_worktrees);
    assert!(
        state
            .settings
            .feedback_message
            .as_deref()
            .is_some_and(|m| m.contains("stale sha256"))
    );

    // Disconnect clears every saving flag and wipes any typed API key.
    state.settings.saving_config = true;
    state.settings.saving_skill = true;
    state.settings.saving_api_key = true;
    state.settings.cleaning_worktrees = true;
    state
        .settings
        .begin_api_key_entry(LlmProviderKind::Anthropic);
    state.settings.edit_api_key(|k| k.push_str("sk-ant-secret"));
    state.disconnect("pipe closed".to_string());
    assert!(!state.settings.saving_config);
    assert!(!state.settings.saving_skill);
    assert!(!state.settings.saving_api_key);
    assert!(!state.settings.cleaning_worktrees);
    assert!(state.settings.api_key_entry.is_none());
}

#[test]
fn api_key_entry_is_masked_never_logged_and_cleared_on_send_and_close() {
    const SECRET: &str = "sk-test-never-leak-987654321";
    let mut state = GuiState::new("E:\\repo".to_string());
    let _ = state.open_settings(SettingsSection::Models);
    state.apply_event(global_env(ServerEvent::SettingsSnapshot {
        raw_toml: SecretText::new(String::new()),
        sha256: "h0".to_string(),
        provider_keys: vec![
            ProviderKeyStatus {
                provider: LlmProviderKind::Anthropic,
                source: ApiKeySource::Keychain,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::OpenAi,
                source: ApiKeySource::Environment,
            },
            ProviderKeyStatus {
                provider: LlmProviderKind::Gemini,
                source: ApiKeySource::None,
            },
        ],
        available_backends: Vec::new(),
        restart_required: vec![],
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));

    state.settings.begin_api_key_entry(LlmProviderKind::Gemini);
    state.settings.edit_api_key(|k| k.push_str(SECRET));

    // Masked display and Debug output must never reveal the secret.
    let masked = state.settings.masked_api_key().expect("masked");
    assert!(!masked.contains("sk-test"));
    assert!(masked.chars().all(|c| c == '•'));
    assert!(!format!("{state:?}").contains("sk-test"));

    // Submitting returns SetProviderApiKey and immediately wipes the input buffer.
    let cmd = state
        .settings
        .submit_api_key_entry()
        .expect("submit command");
    assert_eq!(
        cmd,
        ClientCommand::SetProviderApiKey {
            provider: LlmProviderKind::Gemini,
            api_key: SecretText::new(SECRET.to_string()),
        }
    );
    assert!(!format!("{cmd:?}").contains("sk-test"));
    assert!(state.settings.api_key_entry.is_none());

    // Closing Settings wipes any unsent key.
    state.settings.begin_api_key_entry(LlmProviderKind::OpenAi);
    state.settings.edit_api_key(|k| k.push_str(SECRET));
    state.close_settings_force();
    assert!(state.settings.api_key_entry.is_none());

    // Destructive actions route through PendingConfirmation.
    state.request_confirmation(PendingConfirmation::DeleteProviderApiKey {
        provider: LlmProviderKind::Anthropic,
    });
    assert_eq!(state.key_target(), KeyTarget::Confirmation);
    let del_cmds = state.confirm_pending_action();
    assert_eq!(
        del_cmds,
        vec![ClientCommand::DeleteProviderApiKey {
            provider: LlmProviderKind::Anthropic,
        }]
    );

    state.request_confirmation(PendingConfirmation::CleanupOrphanWorktrees {
        workspace_root: "E:\\repo".to_string(),
    });
    let clean_cmds = state.confirm_pending_action();
    assert_eq!(
        clean_cmds,
        vec![
            ClientCommand::CleanupOrphanWorktrees {
                workspace_root: "E:\\repo".to_string(),
            },
            ClientCommand::GetDiskUsage {
                workspace_root: "E:\\repo".to_string(),
            },
        ]
    );

    state.apply_event(global_env(ServerEvent::OrphanWorktreesCleaned {
        removed: 2,
        kept: vec![KeptWorktree {
            worktree_id: "wt-dirty".to_string(),
            path: "E:\\repo\\.zeal\\worktrees\\wt-dirty".to_string(),
            reason: "uncommitted changes".to_string(),
        }],
    }));
    let (removed, kept) = state
        .settings
        .last_cleanup
        .as_ref()
        .expect("cleanup result");
    assert_eq!(*removed, 2);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].worktree_id, "wt-dirty");
    assert_eq!(kept[0].reason, "uncommitted changes");
}

#[test]
fn settings_key_routing_and_escape_confirmation() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.right_pane_open = true;
    state.input_focus = InputFocus::Terminal;

    state.select_session("streaming".into());
    state.composer_text = "unsent draft".into();
    state.right_pane.open_tab(RightPaneTab::Browser);
    state.right_pane.open_tab(RightPaneTab::Terminal);
    state.input_focus = InputFocus::Terminal;
    state.chat_scroll_state.pinned_to_bottom = false;

    // Opening Settings captures keys so terminal/side-chat/composer never receive them.
    let _ = state.open_settings(SettingsSection::Appearance);
    assert_eq!(state.key_target(), KeyTarget::Settings);

    state.settings.section_search = "headless".into();
    let _ = state.select_settings_section(SettingsSection::BrowserPreview);
    assert!(state.settings.section_search.is_empty());
    // Clean Settings closes immediately on request_close_settings().
    assert!(state.request_close_settings());
    assert!(!state.settings.open);

    assert_eq!(state.active_session_id.as_deref(), Some("streaming"));
    assert_eq!(state.composer_text, "unsent draft");
    assert!(!state.chat_scroll_state.pinned_to_bottom);
    assert_eq!(state.key_target(), KeyTarget::Terminal);

    // Dirty raw TOML editor asks for confirmation before closing.
    let _ = state.open_settings(SettingsSection::General);
    state.settings.open_raw_editor();
    state.settings.focus = SettingsFocus::RawToml;
    state.settings.edit_raw_editor(|b| b.push_str("x = 1\n"));
    assert!(!state.request_close_settings());
    assert!(state.settings.open);
    assert_eq!(
        state.pending_confirmation,
        Some(PendingConfirmation::DiscardSettingsChanges)
    );
    assert_eq!(state.key_target(), KeyTarget::Confirmation);

    // Confirming closes Settings and clears unsaved edits.
    let cmds = state.confirm_pending_action();
    assert!(cmds.is_empty());
    assert!(!state.settings.open);
    assert!(!state.settings.has_unsaved_changes());
}

#[test]
fn settings_window_close_allows_clean_pages_and_guards_unsaved_or_sensitive_state() {
    let mut state = GuiState::new("E:\\repo".to_string());

    // Clean General page, another section, and focused search close in one step.
    let _ = state.open_settings(SettingsSection::General);
    assert!(state.request_window_close());
    assert!(state.pending_confirmation.is_none());

    let _ = state.select_settings_section(SettingsSection::Appearance);
    state.settings.focus = SettingsFocus::SectionSearch;
    state.settings.section_search = "theme".into();
    assert!(state.request_window_close());
    assert!(state.pending_confirmation.is_none());

    // An opened but empty API key entry does not block window close and is cleared.
    let _ = state.select_settings_section(SettingsSection::Models);
    state
        .settings
        .begin_api_key_entry(zeal_protocol::LlmProviderKind::OpenAi);
    assert!(state.request_window_close());
    assert!(state.settings.api_key_entry.is_none());
    assert!(state.pending_confirmation.is_none());

    // A non-empty API key entry asks for confirmation; cancel keeps it, confirm wipes it once.
    state
        .settings
        .begin_api_key_entry(zeal_protocol::LlmProviderKind::OpenAi);
    state.settings.edit_api_key(|s| s.push_str("sk-test"));
    assert!(!state.request_window_close());
    assert_eq!(
        state.pending_confirmation,
        Some(PendingConfirmation::CloseWindowWithUnsavedSettings)
    );
    assert_eq!(state.key_target(), KeyTarget::Confirmation);
    state.cancel_confirmation();
    assert!(state.settings.open);
    assert_eq!(
        state
            .settings
            .api_key_entry
            .as_ref()
            .map(|e| e.char_count()),
        Some(7)
    );

    assert!(!state.request_window_close());
    let cmds = state.confirm_pending_action();
    assert!(cmds.is_empty());
    assert!(!state.settings.open);
    assert!(state.settings.api_key_entry.is_none());
    assert!(state.pending_confirmation.is_none());
    // Re-confirming is a no-op so close completes at most once.
    assert!(state.confirm_pending_action().is_empty());

    // Unsaved raw config edits ask for confirmation; cancel stays on page, confirm discards.
    let _ = state.open_settings(SettingsSection::General);
    state.settings.open_raw_editor();
    state.settings.focus = SettingsFocus::RawToml;
    state.settings.edit_raw_editor(|b| b.push_str("x = 1\n"));
    assert!(!state.request_window_close());
    assert_eq!(
        state.pending_confirmation,
        Some(PendingConfirmation::CloseWindowWithUnsavedSettings)
    );
    state.cancel_confirmation();
    assert!(state.settings.open);
    assert!(state.settings.has_unsaved_changes());

    assert!(!state.request_window_close());
    let cmds = state.confirm_pending_action();
    assert!(cmds.is_empty());
    assert!(!state.settings.open);
    assert!(!state.settings.has_unsaved_changes());
}

#[test]
fn settings_ignores_stale_events_from_other_sessions_or_workspaces() {
    let mut state = GuiState::new("E:\\repo-a".to_string());
    state.select_session("s1".to_string());
    let _ = state.open_settings(SettingsSection::SkillsHub);

    // Request extensions for s1, then switch to s2 before reply arrives.
    let _ = state.select_settings_section(SettingsSection::SkillsHub);
    let _ = state.select_settings_section(SettingsSection::ContextMemory);
    let _ = state.select_settings_section(SettingsSection::DataStorage);
    state.workspace_root = "E:\\repo-b".to_string();
    state.select_session("s2".to_string());

    // Late replies for s1 / repo-a must be ignored.
    state.apply_event(global_env(ServerEvent::ExtensionList {
        servers: vec![McpServerInfo {
            name: "old-mcp".to_string(),
            scope: ExtensionScope::Project,
            target: "cmd".to_string(),
            state: McpServerState::Ready,
            tools: vec![],
            variables: vec![],
            detail: None,
        }],
        plugins: vec![PluginInfo {
            id: "old".to_string(),
            name: "Old".to_string(),
            enabled: true,
            mentions: vec![],
            error: None,
        }],
        skills: vec![SkillInfo {
            name: "old-skill".to_string(),
            description: "stale".to_string(),
            scope: ExtensionScope::Project,
            path: String::new(),
            bytes: 100,
            state: SkillState::Active,
            detail: None,
        }],
    }));
    assert!(state.settings.skills.is_empty());
    assert!(state.settings.mcp_servers.is_empty());

    state.apply_event(global_env(ServerEvent::MemoryList {
        memories: vec![MemoryEntry {
            id: "m-old".to_string(),
            scope: MemoryScope::Workspace,
            content: "stale".to_string(),
            provenance: MemoryProvenance::User,
            approved: true,
            source_session_id: Some("s1".to_string()),
            updated_at: 1,
        }],
    }));
    assert!(state.settings.memories.is_empty());

    state.apply_event(global_env(ServerEvent::DiskUsageReportEvent {
        report: DiskUsageReport {
            db_bytes: 999,
            shadow_bytes: 888,
            worktree_count: 7,
        },
    }));
    assert!(state.settings.disk_usage.is_none());

    // Session-tagged events for another session are also ignored.
    state.apply_event(env(
        "s1",
        99,
        ServerEvent::ExtensionList {
            servers: vec![],
            plugins: vec![],
            skills: vec![SkillInfo {
                name: "wrong-session".to_string(),
                description: "stale".to_string(),
                scope: ExtensionScope::Global,
                path: String::new(),
                bytes: 50,
                state: SkillState::Active,
                detail: None,
            }],
        },
    ));
    assert!(state.settings.skills.is_empty());

    // Global AuditLogReport and ProfileStatsReport apply regardless of active session.
    state.apply_event(global_env(ServerEvent::AuditLogReport {
        entries: vec![AuditLogEntry {
            id: "a1".to_string(),
            session_id: "s1".to_string(),
            backend: "claude".to_string(),
            tool_name: "read_file".to_string(),
            args_json: "{}".to_string(),
            decision: PermissionDecision::AllowOnce,
            rule_matched: "workspace_read".to_string(),
            decided_by: "broker".to_string(),
            created_at: 100,
        }],
    }));
    assert_eq!(state.settings.audit_log.len(), 1);
}

fn snapshot(raw: &str, sha: &str) -> EventEnvelope {
    global_env(ServerEvent::SettingsSnapshot {
        raw_toml: SecretText::new(raw.to_string()),
        sha256: sha.to_string(),
        provider_keys: vec![],
        available_backends: Vec::new(),
        restart_required: vec![],
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    })
}

#[test]
fn a_control_never_replaces_a_config_that_is_not_loaded() {
    let mut state = GuiState::new("E:\\repo".to_string());
    let _ = state.open_settings(SettingsSection::Appearance);
    let settings = &mut state.settings;
    assert_eq!(
        settings.build_set_config_value_command("appearance", "density", "\"compact\""),
        None
    );
    assert_eq!(
        settings.build_remove_config_key_command("daemon", "idle_shutdown_secs"),
        None
    );
    settings.open_raw_editor();
    settings.edit_raw_editor(|text| text.push('x'));
    assert_eq!(settings.build_save_raw_editor_command(), None);
    assert!(settings.feedback_is_error);

    state.apply_event(snapshot("[llm]\nmax_steps = 7\n", "h1"));
    let settings = &mut state.settings;
    let command = settings.build_set_config_value_command("appearance", "density", "\"compact\"");
    let Some(ClientCommand::UpdateSettings {
        raw_toml,
        expected_sha256,
    }) = command
    else {
        panic!("expected UpdateSettings");
    };
    assert!(raw_toml.expose().starts_with("[llm]\nmax_steps = 7\n"));
    assert_eq!(expected_sha256.as_deref(), Some("h1"));
    // A second change waits for the first one, because it would start from the old file.
    assert_eq!(
        settings.build_set_config_value_command("llm", "max_steps", "8"),
        None
    );
}

#[test]
fn a_control_edits_a_config_with_text_in_any_language() {
    let raw = "[llm]\nnote = \"\"\"é ü\nñ 日本\"\"\" # ö\nmax_steps = 7 # für später\n";
    let edited = set_toml_value(raw, "llm", "max_steps", "8").expect("edit");
    assert_eq!(edited, raw.replace("= 7", "= 8"));
}

#[test]
fn unsaved_config_text_survives_other_pages_and_typing_while_saving() {
    let mut state = GuiState::new("E:\\repo".to_string());
    let _ = state.open_settings(SettingsSection::General);
    state.apply_event(snapshot("a = 1\n", "h1"));
    state.settings.open_raw_editor();
    state
        .settings
        .edit_at_cursor(|cursor, text| cursor.insert(text, "# one\n"));

    // Another page, then back.
    state.settings.raw_editor_open = false;
    let _ = state.select_settings_section(SettingsSection::Models);
    assert!(state.settings.has_unsaved_changes());
    state.settings.open_raw_editor();
    assert_eq!(state.settings.raw_editor_text(), "# one\na = 1\n");

    assert!(state.settings.build_save_raw_editor_command().is_some());
    state
        .settings
        .edit_at_cursor(|cursor, text| cursor.insert(text, "# two\n"));
    state.apply_event(global_env(ServerEvent::SettingsReloaded {
        raw_toml: SecretText::new("# one\na = 1\n".to_string()),
        sha256: "h2".to_string(),
        provider_keys: vec![],
        available_backends: Vec::new(),
        restart_required: vec![],
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));
    assert!(!state.settings.raw_editor_outdated);
    assert!(state.settings.raw_editor_dirty);
    let Some(ClientCommand::UpdateSettings {
        raw_toml,
        expected_sha256,
    }) = state.settings.build_save_raw_editor_command()
    else {
        panic!("expected UpdateSettings");
    };
    assert_eq!(raw_toml.expose(), "# two\n# one\na = 1\n");
    assert_eq!(expected_sha256.as_deref(), Some("h2"));
}

#[test]
fn unsaved_skill_text_is_not_replaced() {
    let skill = |name: &str| {
        global_env(ServerEvent::SkillContent {
            name: name.to_string(),
            scope: ExtensionScope::Global,
            path: format!("{name}/SKILL.md"),
            content: SecretText::new(format!("---\nname: {name}\ndescription: d\n---\nBody\n")),
            sha256: format!("sha-{name}"),
        })
    };
    let mut state = GuiState::new("E:\\repo".to_string());
    // Nobody asked for it.
    state.apply_event(skill("other"));
    assert_eq!(state.settings.selected_skill_name, None);
    assert!(
        state
            .settings
            .build_get_skill_content_command("first".to_string(), None)
            .is_some()
    );
    state.apply_event(skill("first"));
    state.settings.focus_editor(SettingsFocus::SkillEditor, 4);
    let line = state
        .settings
        .edit_at_cursor(|cursor, text| cursor.insert(text, " text"));
    assert_eq!(line, Some(4));
    assert!(state.settings.skill_editor_dirty);
    assert_eq!(
        state
            .settings
            .build_get_skill_content_command("second".to_string(), None),
        None
    );
    state.apply_event(skill("second"));
    assert!(state.settings.skill_editor_text.contains("Body text"));

    // Text typed after saving stays unsaved.
    let expected = |command| match command {
        Some(ClientCommand::SaveSkill {
            expected_sha256, ..
        }) => expected_sha256,
        other => panic!("expected SaveSkill, got {other:?}"),
    };
    assert_eq!(
        expected(state.settings.build_save_selected_skill_command()).as_deref(),
        Some("sha-first")
    );
    state
        .settings
        .edit_at_cursor(|cursor, text| cursor.insert(text, "!"));
    // The hash of the text on its way is not known yet.
    assert_eq!(state.settings.build_save_selected_skill_command(), None);
    // The refusal of another command changes nothing about that.
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "no".to_string(),
    }));
    state.apply_event(global_env(ServerEvent::SkillSaved {
        name: "first".to_string(),
        path: "first/SKILL.md".to_string(),
        sha256: "sha-2".to_string(),
    }));
    assert!(state.settings.skill_editor_dirty);
    assert!(state.settings.skill_editor_original.contains("Body text\n"));
    assert_eq!(
        expected(state.settings.build_save_selected_skill_command()).as_deref(),
        Some("sha-2")
    );
}

#[test]
fn a_new_skill_form_keeps_text_that_was_typed_while_saving() {
    let mut state = GuiState::new("E:\\repo".to_string());
    let saved = || {
        global_env(ServerEvent::SkillSaved {
            name: "deploy".to_string(),
            path: "deploy/SKILL.md".to_string(),
            sha256: "sha".to_string(),
        })
    };
    state.settings.new_skill_open = true;
    state.settings.new_skill_form.name = "deploy".to_string();
    state.settings.new_skill_form.description = "Say \"go\": C:\\x".to_string();
    let check = state.settings.new_skill_form.validate();
    assert_eq!(
        check.parsed_description.as_deref(),
        Some("Say \"go\": C:\\x")
    );

    assert!(state.settings.build_save_new_skill_command().is_some());
    state.settings.new_skill_form.body = "More".to_string();
    state.apply_event(saved());
    assert!(state.settings.new_skill_open);
    assert_eq!(state.settings.new_skill_form.body, "More");

    assert!(state.settings.build_save_new_skill_command().is_some());
    state.apply_event(saved());
    assert!(!state.settings.new_skill_open);
    assert!(!state.settings.new_skill_form.has_input());
}

#[test]
fn leaving_the_raw_editor_takes_the_focus_away_and_keeps_its_text() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.apply_event(snapshot("a = 1\n", "h1"));
    state.settings.open_raw_editor();
    state
        .settings
        .edit_at_cursor(|cursor, text| cursor.insert(text, "# one\n"));
    let _ = state.select_settings_section(SettingsSection::Models);
    assert!(!state.settings.raw_editor_open);
    assert_eq!(state.settings.focus, SettingsFocus::None);
    let line = state
        .settings
        .edit_at_cursor(|cursor, text| cursor.insert(text, "x"));
    assert_eq!(line, None, "typing went into the hidden editor");
    state.settings.open_raw_editor();
    assert_eq!(state.settings.raw_editor_text(), "# one\na = 1\n");
}

#[test]
fn a_raw_save_is_recognized_after_another_snapshot() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.apply_event(snapshot("a = 1\n", "h1"));
    state.settings.open_raw_editor();
    let type_line = |state: &mut GuiState| {
        state
            .settings
            .edit_at_cursor(|cursor, text| cursor.insert(text, "# x\n"))
    };
    type_line(&mut state);
    assert!(state.settings.build_save_raw_editor_command().is_some());
    type_line(&mut state);
    // The answer to an earlier request comes first.
    state.apply_event(snapshot("a = 1\n", "h1"));
    state.apply_event(snapshot("# x\na = 1\n", "h2"));
    assert!(!state.settings.raw_editor_outdated);
    assert_eq!(state.settings.raw_editor_base_sha256, "h2");
    assert!(state.settings.raw_editor_dirty);
}

#[test]
fn settings_that_are_not_in_effect_change_nothing_but_say_why() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.apply_event(snapshot("[appearance]\ntheme_mode = \"light\"\n", "h1"));
    let mode = state.theme_mode;
    let mut invalid = snapshot("[appearance]\ntheme_mode = \"dark\"\n[x\n", "h2");
    if let ServerEvent::SettingsSnapshot { problem, .. } = &mut invalid.event {
        *problem = Some("line 3".to_string());
    }
    state.apply_event(invalid);
    assert_eq!(state.settings.config_problem.as_deref(), Some("line 3"));
    assert_eq!(state.theme_mode, mode);
    assert_eq!(state.settings.parsed_config.appearance.theme_mode, "light");
}

#[test]
fn a_session_switch_loads_the_open_page_again_and_drops_a_late_cleanup() {
    let mut state = GuiState::new("E:\\repo-a".to_string());
    state.select_session("s1".to_string());
    let _ = state.open_settings(SettingsSection::DataStorage);
    state.settings.cleaning_worktrees = true;
    state.workspace_root = "E:\\repo-b".to_string();
    state.select_session("s2".to_string());
    state.settings.reset_for_session(true);
    let commands = commands_for_session(&mut state, "s2", 24, 80);
    assert!(commands.iter().any(
        |command| matches!(command, ClientCommand::GetDiskUsage { workspace_root } if *workspace_root == state.workspace_root)
    ));

    let cleaned = |removed| {
        global_env(ServerEvent::OrphanWorktreesCleaned {
            removed,
            kept: vec![],
        })
    };
    state.apply_event(cleaned(3));
    assert_eq!(state.settings.last_cleanup, None);
    state.settings.cleaning_worktrees = true;
    state.apply_event(cleaned(1));
    assert_eq!(state.settings.last_cleanup, Some((1, vec![])));
}

#[test]
fn a_new_memory_is_not_added_to_a_filtered_list() {
    let mut state = GuiState::new("E:\\repo".to_string());
    let saved = |id: &str| {
        global_env(ServerEvent::MemoryChanged {
            change: MemoryChange::Saved,
            memory: MemoryEntry {
                id: id.to_string(),
                scope: MemoryScope::Workspace,
                content: "text".to_string(),
                provenance: MemoryProvenance::User,
                approved: true,
                source_session_id: None,
                updated_at: 1,
            },
        })
    };
    state.apply_event(saved("m1"));
    state.settings.memory_filter = "other".to_string();
    state.apply_event(saved("m2"));
    assert_eq!(state.settings.memories.len(), 1);
}

#[test]
fn editors_show_lines_cursor_and_no_secret() {
    let key = format!("sk-ant-{}", "a1".repeat(20));
    let text = format!("[a]\r\nkey = \"{key}\"\r\nend\t1");
    let lines = editor_lines(&text, Some((1, 12)), "empty");
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "[a]");
    assert!(!lines[1].contains("a1a1"), "{}", lines[1]);
    assert!(lines[1].ends_with('▏'));
    assert_eq!(editor_lines(&text, Some((2, 3)), "empty")[2], "end▏    1");
    assert_eq!(editor_lines("", None, "empty"), ["empty"]);
}

#[test]
fn step_buttons_never_move_a_value_the_wrong_way() {
    assert_eq!(step_value(10u64, 1, 0..=100), Some(11));
    assert_eq!(step_value(100u64, 1, 0..=100), None);
    assert_eq!(step_value(250u8, 5, 0..=90), None);
    assert_eq!(step_value(250u8, -5, 20..=u64::MAX), Some(245));
    assert_eq!(step_value(1usize, -1, 1..=u64::MAX), None);
}

#[test]
fn usage_of_all_time_asks_for_more_than_a_day() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.settings.usage_days = 0;
    let commands = state.open_settings(SettingsSection::Usage);
    let days = commands.iter().find_map(|command| match command {
        ClientCommand::GetUsage { days, .. } => Some(*days),
        _ => None,
    });
    assert_eq!(days, Some(3650));
    state.settings.apply_usage_report(3650, vec![]);
    assert_eq!(state.settings.usage_days, 0);
}

#[test]
fn shortcuts_of_the_config_apply_live() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.apply_event(snapshot(
        "[keybindings.bindings]\npalette = \"ctrl+shift+p\"\n",
        "h1",
    ));
    assert_eq!(
        state.shortcuts.action_for("p", true),
        Some(ShortcutAction::Palette)
    );
    assert_eq!(state.shortcuts.action_for("k", false), None);
}

#[test]
fn movement_is_ignored_while_typing() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.apply_event(snapshot("[keybindings]\npreset = \"vim\"\n", "h1"));
    let down = |state: &GuiState| state.movement("j", false, false, false);

    state.right_pane_open = true;
    state.left_pane_open = true;
    assert_eq!(state.key_target(), KeyTarget::Composer);
    assert_eq!(down(&state), None);
    state.toggle_search();
    assert_eq!(state.key_target(), KeyTarget::Search);
    assert_eq!(down(&state), None);
    state.focus_composer();
    state.right_pane.open_tab(RightPaneTab::Browser);
    state.input_focus = InputFocus::BrowserAddress;
    assert_eq!(state.key_target(), KeyTarget::BrowserAddress);
    assert_eq!(down(&state), None);
    state.right_pane.browser.taken_over = true;
    state.input_focus = InputFocus::BrowserPage;
    assert_eq!(state.key_target(), KeyTarget::BrowserPage);
    assert_eq!(down(&state), None);
    state.right_pane.open_tab(RightPaneTab::Terminal);
    state.input_focus = InputFocus::Terminal;
    assert_eq!(state.key_target(), KeyTarget::Terminal);
    assert_eq!(down(&state), None);
    let _ = state.open_settings(SettingsSection::General);
    assert_eq!(down(&state), Some(Movement::Down));
    state.settings.focus = SettingsFocus::SectionSearch;
    assert_eq!(down(&state), None);
    state.settings.open_raw_editor();
    state.settings.focus = SettingsFocus::None;
    assert_eq!(down(&state), None, "the raw editor is open");
}

#[test]
fn the_conversation_takes_movement_keys_and_no_permission_question_does() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state.apply_event(snapshot("[keybindings]\npreset = \"vim\"\n", "h1"));
    state.focus_conversation();
    assert_eq!(
        state.key_target(),
        KeyTarget::Composer,
        "nothing to scroll yet"
    );
    state
        .blocks
        .push(ChatBlock::SystemNotice("hello".to_string()));
    state.focus_conversation();
    assert_eq!(state.key_target(), KeyTarget::Conversation);
    assert_eq!(
        state.movement("j", false, false, false),
        Some(Movement::Down)
    );
    state.pending_confirmation = Some(PendingConfirmation::DiscardWorktree {
        worktree_id: "w".to_string(),
    });
    assert_eq!(state.key_target(), KeyTarget::Confirmation);
    assert_eq!(state.movement("j", false, false, false), None);
}

#[test]
fn a_changed_preset_applies_at_once() {
    let mut state = GuiState::new("E:\\repo".to_string());
    state
        .blocks
        .push(ChatBlock::SystemNotice("hello".to_string()));
    state.focus_conversation();
    assert_eq!(
        state.key_target(),
        KeyTarget::Composer,
        "standard has no such focus"
    );
    state.apply_event(snapshot("[keybindings]\npreset = \"vim\"\n", "h1"));
    assert_eq!(state.shortcuts.label(ShortcutAction::Palette), "Ctrl+P");
    state.focus_conversation();
    assert_eq!(state.key_target(), KeyTarget::Conversation);
    state.apply_event(global_env(ServerEvent::SettingsReloaded {
        raw_toml: SecretText::new("[keybindings]\npreset = \"standard\"\n".to_string()),
        sha256: "h2".to_string(),
        provider_keys: Vec::new(),
        available_backends: Vec::new(),
        restart_required: Vec::new(),
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));
    assert_eq!(state.shortcuts.label(ShortcutAction::Palette), "Ctrl+K");
    assert_eq!(state.key_target(), KeyTarget::Composer);
}

fn browser_info(detected: &[(&str, &str)], profile_bytes: Option<u64>) -> EventEnvelope {
    global_env(ServerEvent::BrowserInfo {
        detected: detected
            .iter()
            .map(|(name, path)| DetectedBrowser {
                name: (*name).to_string(),
                path: (*path).to_string(),
            })
            .collect(),
        profile_bytes,
    })
}

fn browser_settings(config: &str) -> GuiState {
    let mut state = GuiState::new("E:\\repo".to_string());
    let _ = state.open_settings(SettingsSection::BrowserPreview);
    state.apply_event(snapshot(config, "h1"));
    state
}

fn saved_toml(command: Option<ClientCommand>) -> String {
    match command {
        Some(ClientCommand::UpdateSettings { raw_toml, .. }) => raw_toml.expose().to_string(),
        other => panic!("expected UpdateSettings, got {other:?}"),
    }
}

#[test]
fn the_browser_section_asks_for_browser_info() {
    let mut state = GuiState::new("E:\\repo".to_string());
    let commands = state.open_settings(SettingsSection::BrowserPreview);
    assert!(commands.contains(&ClientCommand::GetSettings));
    assert!(commands.contains(&ClientCommand::GetBrowserInfo {
        workspace_root: Some("E:\\repo".to_string()),
    }));

    let mut state = GuiState::new(String::new());
    let commands = state.open_settings(SettingsSection::BrowserPreview);
    assert!(commands.contains(&ClientCommand::GetBrowserInfo {
        workspace_root: None,
    }));
}

#[test]
fn browser_info_fills_the_selector_with_automatic_first() {
    let mut state = browser_settings("");
    state.apply_event(browser_info(&[("Edge", "C:\\edge.exe")], Some(2048)));
    state.apply_event(browser_info(&[("Edge", "C:\\edge.exe")], Some(2048)));
    let choices = state.settings.browser_choices();
    assert_eq!(choices.len(), 2);
    assert_eq!(choices[0].label, "Automatic");
    assert_eq!(choices[0].path, None);
    assert!(choices[0].selected);
    assert_eq!(choices[1].label, "Edge");
    assert!(!choices[1].selected);
    assert_eq!(
        state.settings.browser_info.as_ref().and_then(|info| info.1),
        Some(2048)
    );

    let chosen = state.settings.select_browser(Some("C:\\edge.exe"));
    let raw = saved_toml(chosen);
    let config: zeal_core::config::ZealConfig = toml::from_str(&raw).expect("config");
    assert_eq!(config.browser.executable, Some("C:\\edge.exe".into()));

    // A configured program that was not detected stays visible and selected.
    state.apply_event(snapshot(
        "[browser]\nexecutable = 'D:\\my\\chrome.exe'\n",
        "h2",
    ));
    let choices = state.settings.browser_choices();
    assert_eq!(choices.len(), 3);
    assert_eq!(choices[2].path.as_deref(), Some("D:\\my\\chrome.exe"));
    assert!(choices[2].selected);
    assert!(!choices[0].selected);
    let automatic = saved_toml(state.settings.select_browser(None));
    assert!(!automatic.contains("executable"), "{automatic}");

    // A late reply changes no edit, also when the view is closed.
    state.settings.allowed_origin_input = "typed".to_string();
    state.apply_event(browser_info(&[], None));
    assert_eq!(state.settings.allowed_origin_input, "typed");
    state.close_settings_force();
    state.apply_event(browser_info(&[], None));
    assert!(!state.settings.open);
}

#[test]
fn origin_entries_are_checked_before_saving() {
    assert!(check_origin_entry("example.com").is_ok());
    assert!(check_origin_entry(" localhost:3000 ").is_ok());
    assert!(check_origin_entry("*.example.com").is_ok());
    for bad in ["", "  ", "http://example.com", "a b"] {
        assert!(check_origin_entry(bad).is_err(), "{bad:?}");
    }

    let mut state = browser_settings("[browser]\nallowed_origins = [\"a.test\"]\n");
    for bad in ["http://b.test", "a.test"] {
        state.settings.allowed_origin_input = bad.to_string();
        assert_eq!(state.settings.add_origin(OriginList::Allowed), None);
        assert!(state.settings.feedback_is_error);
        assert_eq!(state.settings.allowed_origin_input, bad);
    }

    // The daemon decides: what it refuses stays in the field.
    state.settings.allowed_origin_input = "b.test/x".to_string();
    let raw = saved_toml(state.settings.add_origin(OriginList::Allowed));
    assert!(raw.contains("b.test/x"), "{raw}");
    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "allowed_origins: entry 2 is not a host or host:port".to_string(),
    }));
    assert_eq!(state.settings.allowed_origin_input, "b.test/x");
    assert!(
        state
            .settings
            .feedback_message
            .as_deref()
            .is_some_and(|message| message.contains("entry 2"))
    );

    // The field empties when the daemon has saved the entry.
    state.settings.blocked_origin_input = " ads.test ".to_string();
    let raw = saved_toml(state.settings.add_origin(OriginList::Blocked));
    assert_eq!(state.settings.blocked_origin_input, " ads.test ");
    state.apply_event(snapshot(&raw, "h2"));
    assert_eq!(state.settings.blocked_origin_input, "");
    assert_eq!(
        state.settings.parsed_config.browser.blocked_origins,
        ["ads.test"]
    );
    assert_eq!(state.settings.allowed_origin_input, "b.test/x");

    let raw = saved_toml(state.settings.remove_origin(OriginList::Allowed, "a.test"));
    assert!(raw.contains("allowed_origins = []"), "{raw}");
}

#[test]
fn deleting_history_needs_a_second_click_and_stays_in_the_workspace() {
    let mut state = GuiState::new("E:\\repo".to_string());
    let commands = state.open_settings(SettingsSection::History);
    let list = ClientCommand::GetBrowserHistory {
        workspace_root: "E:\\repo".to_string(),
        query: "".into(),
    };
    assert!(commands.contains(&list));
    state.apply_event(snapshot("", "h1"));

    for (deletion, command) in [
        (
            HistoryDeletion::Entry(7),
            ClientCommand::DeleteBrowserHistoryEntry {
                workspace_root: "E:\\repo".to_string(),
                entry_id: 7,
            },
        ),
        (
            HistoryDeletion::All,
            ClientCommand::ClearBrowserHistory {
                workspace_root: "E:\\repo".to_string(),
            },
        ),
    ] {
        let settings = &mut state.settings;
        assert!(
            settings
                .click_delete_history("E:\\repo", deletion)
                .is_empty()
        );
        // The first click of one workspace does not confirm for another.
        assert!(
            settings
                .click_delete_history("E:\\other", deletion)
                .is_empty()
        );
        assert!(
            settings
                .click_delete_history("E:\\repo", deletion)
                .is_empty()
        );
        assert_eq!(
            settings.click_delete_history("E:\\repo", deletion),
            [command, list.clone()]
        );
        // Another deletion takes the first click back, and never touches the profile.
        assert!(
            settings
                .click_delete_history("E:\\repo", deletion)
                .is_empty()
        );
        assert!(settings.click_clear_profile("E:\\repo").is_empty());
        assert!(!settings.history_armed("E:\\repo", deletion));
    }

    // A shorter retention deletes entries, so it asks first; a longer one does not.
    assert!(state.settings.select_retention("E:\\repo", 7).is_empty());
    let commands = state.settings.select_retention("E:\\repo", 7);
    assert!(saved_toml(commands.first().cloned()).contains("history_retention_days = 7"));
    state.apply_event(snapshot("[browser]\nhistory_retention_days = 7\n", "h2"));
    assert!(!state.settings.select_retention("E:\\repo", 90).is_empty());
}

#[test]
fn clearing_the_profile_needs_a_second_click() {
    let clear = vec![
        ClientCommand::ClearBrowserProfile {
            workspace_root: "E:\\repo".to_string(),
        },
        ClientCommand::GetBrowserInfo {
            workspace_root: Some("E:\\repo".to_string()),
        },
    ];
    let mut state = browser_settings("");
    assert!(state.settings.click_clear_profile("E:\\repo").is_empty());
    assert!(state.settings.clear_profile_armed("E:\\repo"));
    assert_eq!(state.settings.click_clear_profile("E:\\repo"), clear);
    assert!(!state.settings.clear_profile_armed("E:\\repo"));

    // Another workspace, another section, a closed view and another action start again.
    let _ = state.settings.click_clear_profile("E:\\repo");
    assert!(state.settings.click_clear_profile("E:\\other").is_empty());
    let _ = state.settings.click_clear_profile("E:\\repo");
    let _ = state.select_settings_section(SettingsSection::Usage);
    let _ = state.select_settings_section(SettingsSection::BrowserPreview);
    assert!(state.settings.click_clear_profile("E:\\repo").is_empty());
    state.close_settings_force();
    assert!(!state.settings.clear_profile_armed("E:\\repo"));
    let _ = state.open_settings(SettingsSection::BrowserPreview);
    let _ = state.settings.click_clear_profile("E:\\repo");
    assert!(
        state
            .settings
            .build_set_config_value_command("browser", "headless", "false")
            .is_some()
    );
    assert!(!state.settings.clear_profile_armed("E:\\repo"));

    assert!(state.settings.click_clear_profile("").is_empty());
    assert!(!state.settings.clear_profile_armed(""));

    state.apply_event(global_env(ServerEvent::CommandRejected {
        reason: "close the browser before its profile is deleted".to_string(),
    }));
    assert!(state.settings.feedback_is_error);
    assert!(
        state
            .settings
            .feedback_message
            .as_deref()
            .is_some_and(|message| message.contains("close the browser"))
    );
}

#[test]
fn hub_projection() {
    use zeal_gui::connections::{HubConfirmation, HubFocus};
    use zeal_protocol::{
        ConnectionAccessHint, ConnectionAction, ConnectionEntry, ConnectionHealth, ConnectionKey,
        ConnectionMembership, ConnectionMutation, ConnectionSourceKind,
    };

    fn entry(
        source: ConnectionSourceKind,
        id: &str,
        name: &str,
        scope: ExtensionScope,
        membership: ConnectionMembership,
        health: ConnectionHealth,
    ) -> ConnectionEntry {
        ConnectionEntry {
            key: ConnectionKey {
                source,
                id: id.to_string(),
            },
            name: name.to_string(),
            source,
            scope,
            membership,
            health,
            access: ConnectionAccessHint::ReadOnly,
            purpose: None,
            target: None,
            mentions: Vec::new(),
            example_mentions: Vec::new(),
            tools: Vec::new(),
            tools_discovered: false,
            requirements: Vec::new(),
            actions: match membership {
                ConnectionMembership::Connected => vec![ConnectionAction::Disconnect],
                ConnectionMembership::Available => vec![ConnectionAction::Connect],
                ConnectionMembership::Workspace => vec![ConnectionAction::InspectTrust],
                ConnectionMembership::NeedsAttention => Vec::new(),
            },
            detail: None,
            server_name: None,
        }
    }

    let mut enabled_plugin = entry(
        ConnectionSourceKind::InstalledPlugin,
        "local-tracker",
        "Local Tracker",
        ExtensionScope::Plugin,
        ConnectionMembership::Connected,
        ConnectionHealth::Ready,
    );
    enabled_plugin.mentions = vec!["@tracker:".to_string()];
    enabled_plugin.example_mentions = vec!["@tracker:issue/42".to_string()];
    let mut disabled_github = entry(
        ConnectionSourceKind::BuiltinPreset,
        "github",
        "GitHub",
        ExtensionScope::Plugin,
        ConnectionMembership::Available,
        ConnectionHealth::Idle,
    );
    disabled_github.mentions = vec!["@github:".to_string()];
    disabled_github.example_mentions = vec!["@github:pr/123".to_string()];
    let global_mcp = entry(
        ConnectionSourceKind::GlobalMcp,
        "docs-mcp",
        "Docs",
        ExtensionScope::Global,
        ConnectionMembership::Connected,
        ConnectionHealth::Idle,
    );
    let project_mcp = entry(
        ConnectionSourceKind::ProjectMcp,
        "design-tools",
        "Design Tools",
        ExtensionScope::Project,
        ConnectionMembership::Workspace,
        ConnectionHealth::Restricted,
    );
    let invalid_manifest = entry(
        ConnectionSourceKind::InvalidPlugin,
        "broken-manifest",
        "Broken Plugin",
        ExtensionScope::Plugin,
        ConnectionMembership::NeedsAttention,
        ConnectionHealth::Invalid,
    );
    let mixed = vec![
        enabled_plugin.clone(),
        disabled_github.clone(),
        global_mcp.clone(),
        project_mcp.clone(),
        invalid_manifest.clone(),
    ];

    // Opening Settings -> Plugins emits GetConnections even when active_session_id is None.
    let mut state = GuiState::new("E:\\workspace\\zeal".to_string());
    assert!(state.active_session_id.is_none());
    let no_session_cmds = state.open_settings(SettingsSection::Plugins);
    let first_req = no_session_cmds
        .iter()
        .find_map(|c| match c {
            ClientCommand::GetConnections {
                request_id,
                session_id,
            } => Some((*request_id, session_id.clone())),
            _ => None,
        })
        .expect("opening Settings -> Plugins emits GetConnections without a session");
    assert_eq!(first_req.1, None);

    // Deliver mixed snapshot for global scope.
    state.apply_event(global_env(ServerEvent::ConnectionsSnapshot {
        request_id: first_req.0,
        session_id: None,
        revision: "rev-1".to_string(),
        workspace_trusted: None,
        plugins_dir_hint: "C:\\Users\\dev\\.zeal\\plugins".to_string(),
        entries: mixed.clone(),
    }));
    assert!(state.connections.has_snapshot);
    assert_eq!(state.connections.revision.as_deref(), Some("rev-1"));

    // Settings linked list contains ONLY linked global items (enabled plugin + global MCP).
    let linked_ids: Vec<&str> = state
        .connections
        .settings_linked_entries()
        .iter()
        .map(|e| e.key.id.as_str())
        .collect();
    assert_eq!(linked_ids, vec!["local-tracker", "docs-mcp"]);

    // Hub shows every scoped item once in its proper group.
    let groups = state.connections.filtered_groups();
    assert_eq!(
        groups
            .connected
            .iter()
            .map(|e| e.key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["local-tracker", "docs-mcp"]
    );
    assert_eq!(
        groups
            .available
            .iter()
            .map(|e| e.key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["github"]
    );
    assert_eq!(
        groups
            .workspace
            .iter()
            .map(|e| e.key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["design-tools"]
    );
    assert_eq!(
        groups
            .needs_attention
            .iter()
            .map(|e| e.key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["broken-manifest"]
    );

    // Search by display name, ID, and mention prefix (case-insensitive).
    state.connections.set_query("LOCAL TRACKER".to_string());
    assert_eq!(
        state
            .connections
            .visible_keys()
            .iter()
            .map(|k| k.id.as_str())
            .collect::<Vec<_>>(),
        vec!["local-tracker"]
    );
    state.connections.set_query("DOCS-MCP".to_string());
    assert_eq!(
        state
            .connections
            .visible_keys()
            .iter()
            .map(|k| k.id.as_str())
            .collect::<Vec<_>>(),
        vec!["docs-mcp"]
    );
    state.connections.set_query("@GITHUB:".to_string());
    assert_eq!(
        state
            .connections
            .visible_keys()
            .iter()
            .map(|k| k.id.as_str())
            .collect::<Vec<_>>(),
        vec!["github"]
    );
    state.connections.set_query(String::new());

    // Select a row, refresh with row moved -> preserves query & selected_key and announces move.
    state.connections.open = true;
    state.connections.selected_key = Some(global_mcp.key.clone());
    let move_cmd = state.connections.request_refresh(None);
    let move_req_id = match move_cmd {
        ClientCommand::GetConnections { request_id, .. } => request_id,
        other => panic!("expected GetConnections, got {other:?}"),
    };
    let moved_entries = vec![
        global_mcp.clone(),
        enabled_plugin.clone(),
        disabled_github.clone(),
        project_mcp.clone(),
        invalid_manifest.clone(),
    ];
    state.apply_event(global_env(ServerEvent::ConnectionsSnapshot {
        request_id: move_req_id,
        session_id: None,
        revision: "rev-2".to_string(),
        workspace_trusted: None,
        plugins_dir_hint: "C:\\Users\\dev\\.zeal\\plugins".to_string(),
        entries: moved_entries.clone(),
    }));
    assert_eq!(
        state.connections.selected_key.as_ref(),
        Some(&global_mcp.key)
    );
    assert!(
        state.connections.announcement.is_some(),
        "expected announcement when selected row moves position"
    );

    // Switch session (scope change), then deliver stale replies (wrong request_id, old session, old gen).
    state.select_session("sess-a".to_string());
    let sess_a_cmds = state.take_connection_commands();
    let sess_a_req = sess_a_cmds
        .iter()
        .find_map(|c| match c {
            ClientCommand::GetConnections {
                request_id,
                session_id,
            } => Some((*request_id, session_id.clone())),
            _ => None,
        })
        .expect("scope change refreshes open hub");
    assert_eq!(sess_a_req.1.as_deref(), Some("sess-a"));

    // Stale reply with old session_id is ignored.
    let stale_applied = state.connections.apply_snapshot(
        sess_a_req.0,
        None,
        "rev-stale".to_string(),
        None,
        "old".to_string(),
        vec![disabled_github.clone()],
    );
    assert!(!stale_applied);

    // Stale reply with old request_id is ignored.
    let stale_req_applied = state.connections.apply_snapshot(
        move_req_id,
        Some("sess-a".to_string()),
        "rev-stale-id".to_string(),
        Some(true),
        "old".to_string(),
        vec![disabled_github.clone()],
    );
    assert!(!stale_req_applied);

    // Deliver the valid sess-a snapshot.
    state.apply_event(global_env(ServerEvent::ConnectionsSnapshot {
        request_id: sess_a_req.0,
        session_id: Some("sess-a".to_string()),
        revision: "rev-3".to_string(),
        workspace_trusted: Some(true),
        plugins_dir_hint: "C:\\Users\\dev\\.zeal\\plugins".to_string(),
        entries: moved_entries.clone(),
    }));
    assert_eq!(state.connections.revision.as_deref(), Some("rev-3"));
    assert_eq!(
        state.connections.snapshot_session_id.as_deref(),
        Some("sess-a")
    );
    assert_eq!(
        state.connections.selected_key.as_ref(),
        Some(&global_mcp.key)
    );

    // Stale reply from old transport_generation is ignored after disconnect.
    let pre_disconnect_cmd = state
        .connections
        .request_refresh(Some("sess-a".to_string()));
    let pre_disconnect_id = match pre_disconnect_cmd {
        ClientCommand::GetConnections { request_id, .. } => request_id,
        other => panic!("expected GetConnections, got {other:?}"),
    };
    state.disconnect("pipe closed".to_string());
    let post_disconnect_stale = state.connections.apply_snapshot(
        pre_disconnect_id,
        Some("sess-a".to_string()),
        "rev-old-gen".to_string(),
        Some(false),
        "old".to_string(),
        Vec::new(),
    );
    assert!(!post_disconnect_stale);
    assert_eq!(state.connections.revision.as_deref(), Some("rev-3"));
    assert_eq!(
        state.connections.selected_key.as_ref(),
        Some(&global_mcp.key)
    );

    // Dirty Settings blocks direct mutation and sets DirtySettings confirmation.
    state.settings.raw_editor_dirty = true;
    let action = ConnectionMutation::EnablePlugin {
        id: "github".to_string(),
    };
    let blocked =
        state
            .connections
            .request_mutation(disabled_github.key.clone(), action.clone(), true);
    assert!(blocked.is_none());
    assert_eq!(
        state.connections.confirmation,
        Some(HubConfirmation::DirtySettings {
            key: disabled_github.key.clone(),
            action: action.clone(),
        })
    );
    assert_eq!(state.connections.focus, HubFocus::Confirm);
    assert!(state.settings.raw_editor_dirty);
    state.settings.raw_editor_dirty = false;

    // Duplicate confirmation clicks while a mutation is in flight are suppressed.
    let first_mut = state
        .connections
        .request_mutation(disabled_github.key.clone(), action.clone(), false)
        .expect("first mutation emits UpdateConnection");
    let first_mut_id = match first_mut {
        ClientCommand::UpdateConnection {
            request_id,
            action: a,
            expected_revision,
        } => {
            assert_eq!(a, action);
            assert_eq!(expected_revision, "rev-3");
            request_id
        }
        other => panic!("expected UpdateConnection, got {other:?}"),
    };
    assert!(
        state
            .connections
            .request_mutation(disabled_github.key.clone(), action.clone(), false)
            .is_none()
    );

    // Failed save preserves last confirmed entries and sets error.
    state.apply_event(global_env(ServerEvent::ConnectionActionFailed {
        request_id: first_mut_id,
        reason: "revision conflict".to_string(),
    }));
    assert!(!state.connections.mutating);
    assert_eq!(
        state.connections.error.as_deref(),
        Some("revision conflict")
    );
    assert_eq!(
        state
            .connections
            .settings_linked_entries()
            .iter()
            .map(|e| e.key.id.as_str())
            .collect::<Vec<_>>(),
        vec!["docs-mcp", "local-tracker"]
    );

    // Successful save triggers read-only refresh; if that refresh fails, saved_refresh_needed == true
    // and retry_refresh sends GetConnections ONLY (never repeats UpdateConnection).
    let second_mut = state
        .connections
        .request_mutation(disabled_github.key.clone(), action.clone(), false)
        .expect("retry mutation emits UpdateConnection");
    let second_mut_id = match second_mut {
        ClientCommand::UpdateConnection { request_id, .. } => request_id,
        other => panic!("expected UpdateConnection, got {other:?}"),
    };
    state.apply_event(global_env(ServerEvent::ConnectionUpdated {
        request_id: second_mut_id,
        action,
        revision: "rev-4".to_string(),
        note: Some("Enabled GitHub".to_string()),
    }));
    let followups = state.take_connection_commands();
    assert_eq!(followups.len(), 1);
    assert!(matches!(
        &followups[0],
        ClientCommand::GetConnections { session_id, .. } if session_id.as_deref() == Some("sess-a")
    ));
    assert!(state.connections.awaiting_post_save_refresh);

    // Simulate disconnect before post-save refresh arrives.
    state.disconnect("network blip".to_string());
    assert!(state.connections.saved_refresh_needed);

    let retry_cmd = state.connections.retry_refresh(Some("sess-a".to_string()));
    assert!(matches!(
        retry_cmd,
        ClientCommand::GetConnections {
            session_id: Some(ref sid),
            ..
        } if sid == "sess-a"
    ));
    assert!(!matches!(retry_cmd, ClientCommand::UpdateConnection { .. }));

    // (a) invalidate_for_scope_change retains global plugin rows while dropping project MCPs.
    let refresh_c = state
        .connections
        .request_refresh(Some("sess-a".to_string()));
    let refresh_c_id = match refresh_c {
        ClientCommand::GetConnections { request_id, .. } => request_id,
        other => panic!("expected GetConnections, got {other:?}"),
    };
    state.apply_event(global_env(ServerEvent::ConnectionsSnapshot {
        request_id: refresh_c_id,
        session_id: Some("sess-a".to_string()),
        revision: "rev-5".to_string(),
        workspace_trusted: Some(true),
        plugins_dir_hint: "/tmp/plugins".to_string(),
        entries: vec![enabled_plugin, global_mcp, project_mcp],
    }));
    let _ = state
        .connections
        .invalidate_for_scope_change(Some("sess-c".to_string()));
    assert!(
        state
            .connections
            .entries
            .iter()
            .any(|e| e.key.id == "local-tracker" && e.scope == ExtensionScope::Plugin)
    );
    assert!(
        !state
            .connections
            .entries
            .iter()
            .any(|e| e.scope == ExtensionScope::Project)
    );

    // (b) SettingsReloaded while mutating == true does not emit a premature refresh.
    state.connections.open = true;
    state.connections.revision = Some("rev-5".to_string());
    let third_mut = state
        .connections
        .request_mutation(
            ConnectionKey {
                source: ConnectionSourceKind::BuiltinPreset,
                id: "github".to_string(),
            },
            ConnectionMutation::EnablePlugin {
                id: "github".to_string(),
            },
            false,
        )
        .expect("mutation emits UpdateConnection");
    let third_mut_id = match third_mut {
        ClientCommand::UpdateConnection { request_id, .. } => request_id,
        other => panic!("expected UpdateConnection, got {other:?}"),
    };
    state.settings.open = true;
    state.settings.section = SettingsSection::Plugins;
    assert!(state.connections.mutating);
    state.apply_event(global_env(ServerEvent::SettingsReloaded {
        raw_toml: SecretText::new(String::new()),
        sha256: "sha-mut".to_string(),
        provider_keys: Vec::new(),
        available_backends: Vec::new(),
        restart_required: Vec::new(),
        problem: None,
        sandbox_support: None,
        setup_status: None,
        has_prior_sessions: true,
        provider_health: Vec::new(),
    }));
    assert!(state.take_connection_commands().is_empty());

    // (c) apply_send_failure clears in-flight state and marks saved_refresh_needed on post-save send failure.
    state.apply_event(global_env(ServerEvent::ConnectionUpdated {
        request_id: third_mut_id,
        action: ConnectionMutation::EnablePlugin {
            id: "github".to_string(),
        },
        revision: "rev-6".to_string(),
        note: None,
    }));
    let _ = state.take_connection_commands();
    assert!(state.connections.awaiting_post_save_refresh);
    state.connections.apply_send_failure();
    assert!(!state.connections.loading);
    assert!(!state.connections.mutating);
    assert!(!state.connections.checking_setup);
    assert!(state.connections.saved_refresh_needed);
    assert_eq!(
        state.connections.error.as_deref(),
        Some("Saved, refresh needed: daemon is unavailable.")
    );
}

#[test]
fn git_page_stays_local_and_saves_a_windows_worktree_folder() {
    let mut state = GuiState::new("E:\\workspace\\zeal".to_string());
    state.select_session("sess-1".to_string());
    let commands = state.open_settings(SettingsSection::GitWorktrees);
    assert!(commands.iter().any(|c| matches!(
        c,
        ClientCommand::GetGitPreferences { workspace_root } if workspace_root == "E:\\workspace\\zeal"
    )));
    assert!(commands.contains(&ClientCommand::GetGitHubAccounts));
    assert!(
        !commands
            .iter()
            .any(|c| matches!(c, ClientCommand::GetSessionPulls { .. }))
    );

    let reply = |root: &str| {
        global_env(ServerEvent::GitPreferences {
            workspace_root: root.to_string(),
            worktrees: WorktreeLocation::default(),
            origin: Some(("Acme".to_string(), "Zeal".to_string())),
            repos: Vec::new(),
        })
    };
    state.apply_event(reply("E:\\workspace\\other"));
    assert!(state.settings.git_preferences.is_none(), "stale reply");
    state.apply_event(reply("E:\\workspace\\zeal"));
    assert!(state.settings.git_preferences.is_some());

    let path = r"D:\zeal worktrees\new";
    state.settings.config_loaded = true;
    state.settings.config_toml = SecretText::new("[logging]\nlevel = \"info\"\n".to_string());
    let Some(ClientCommand::UpdateSettings { raw_toml, .. }) =
        state.settings.build_set_worktree_root_command(path)
    else {
        panic!("expected a save");
    };
    let saved: zeal_core::ZealConfig = toml::from_str(raw_toml.expose()).expect("valid");
    assert_eq!(
        saved.worktrees.root.as_deref(),
        Some(std::path::Path::new(path))
    );
    // A rejected save leaves the text that the page shows as it was.
    assert!(!state.settings.config_toml.expose().contains("worktrees"));

    state.settings.config_toml = raw_toml;
    state.settings.saving_config = false;
    let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = state
        .settings
        .build_remove_config_key_command("worktrees", "root")
    else {
        panic!("expected a reset");
    };
    assert!(!raw_toml.expose().contains("root ="));
}

#[test]
fn a_window_without_the_git_page_follows_a_discovery_choice_of_another() {
    let mut state = GuiState::new("E:\\workspace\\zeal".to_string());
    state.select_session("sess-1".to_string());
    let _ = state.take_git_commands();
    state.apply_event(global_env(ServerEvent::RepoPullDiscoveryUpdated {
        repos: Vec::new(),
    }));
    assert!(matches!(
        state.take_git_commands().as_slice(),
        [ClientCommand::GetSessionPulls { session_id, .. }] if session_id == "sess-1"
    ));
}

#[test]
fn provider_switches_confirm_before_turning_off_and_filter_new_chats() {
    let raw = "[routing]\ndefault_backend = \"codex\"\n";
    let mut state = GuiState::new_without_workspace();
    state.available_backends = [BackendKind::Claude, BackendKind::Codex]
        .map(|backend| BackendAvailability {
            backend,
            acp_agent: None,
            available: true,
        })
        .to_vec();
    let load = |state: &mut GuiState, raw: &str| {
        state.apply_event(global_env(ServerEvent::SettingsSnapshot {
            raw_toml: SecretText::new(raw.to_string()),
            sha256: "hash".to_string(),
            provider_keys: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            available_backends: state.available_backends.clone(),
            has_prior_sessions: true,
            provider_health: Vec::new(),
            sandbox_support: Default::default(),
            setup_status: None,
        }));
    };
    load(&mut state, raw);
    state.active_backend = BackendKind::Codex;
    state.setup.provider_health = vec![zeal_protocol::ProviderHealthEntry {
        backend: BackendKind::Codex,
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
        accounts: Vec::new(),
        named_accounts: Vec::new(),
        last_checked_at: 1,
    }];
    let offers_codex = |state: &GuiState| {
        state
            .visible_model_groups()
            .iter()
            .flat_map(|group| &group.models)
            .filter(|model| model.backend == BackendKind::Codex)
            .count()
    };
    let all = offers_codex(&state);
    assert!(all > 1);

    // Turning off asks first, and cancelling sends nothing.
    assert!(state.toggle_provider(&ProviderId::Codex).is_none());
    let text = state
        .pending_confirmation
        .as_ref()
        .expect("dialog")
        .description();
    assert!(text.contains("Codex is your default"), "{text}");
    state.cancel_confirmation();
    assert!(state.confirm_pending_action().is_empty());

    state.toggle_provider(&ProviderId::Codex);
    let commands = state.confirm_pending_action();
    let [
        ClientCommand::UpdateSettings {
            raw_toml,
            expected_sha256,
        },
    ] = commands.as_slice()
    else {
        panic!("expected one save, got {commands:?}");
    };
    assert_eq!(expected_sha256.as_deref(), Some("hash"));
    assert!(raw_toml.expose().contains("disabled = [\"codex\"]"));

    load(&mut state, raw_toml.expose());
    let rows = provider_rows(
        &state.available_backends,
        &state.settings.provider_keys,
        &state.settings.parsed_config,
        &[zeal_protocol::ProviderHealthEntry {
            sign_in: Some(zeal_protocol::CliSignIn::SignedOut),
            ..state.setup.provider_health[0].clone()
        }],
    );
    let codex = rows
        .iter()
        .find(|r| r.id == ProviderId::Codex)
        .expect("row");
    assert!(!codex.enabled && codex.ready);
    assert_eq!(codex.account_text, "Signed out");
    // Disabled Codex disappears from picker groups while keeping the active chat identity intact.
    assert_eq!(offers_codex(&state), 0);
    assert_eq!(state.active_model_spec().backend, BackendKind::Codex);
    assert!(
        state
            .provider_off_notice()
            .expect("notice")
            .contains("Codex is off")
    );
    // Even a chat with messages hides disabled entries from browsing while keeping its route intact.
    state.blocks.push(ChatBlock::User("hi".to_string()));
    assert_eq!(offers_codex(&state), 0);
    assert_eq!(state.active_backend, BackendKind::Codex);
    assert_eq!(state.active_model_spec().backend, BackendKind::Codex);
    assert!(state.provider_off_notice().is_none());
}

#[test]
fn browsing_preferences_are_saved_as_literals() {
    assert_eq!(next_zoom(105, true), Some(110));
    assert_eq!(next_zoom(105, false), Some(100));
    assert_eq!(next_zoom(200, true), None);
    assert_eq!(next_zoom(50, false), None);

    let mut state = browser_settings("[browser]\nzoom_percent = 125\n");
    let raw = saved_toml(state.settings.step_zoom(true));
    assert!(raw.contains("zoom_percent = 150"), "{raw}");

    let mut state = browser_settings("");
    assert_eq!(state.settings.new_tab_choice(), NewTabChoice::Google);
    assert_eq!(state.settings.select_new_tab(NewTabChoice::Custom), None);
    assert_eq!(state.settings.focus, SettingsFocus::NewTabUrl);
    state
        .settings
        .new_tab_input_mut()
        .push_str("https://a.test/?q=\"x\"");
    let raw = saved_toml(state.settings.save_new_tab_url());
    assert!(raw.contains("new_tab_url"), "{raw}");
    // Refused by the daemon: the typed address stays.
    state.apply_event(EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event: ServerEvent::CommandRejected {
            reason: "no".to_string(),
        },
    });
    assert_eq!(state.settings.new_tab_input(), "https://a.test/?q=\"x\"");

    let mut state = browser_settings("");
    state.settings.new_tab_input_mut().push_str("file:///c:/x");
    assert_eq!(state.settings.save_new_tab_url(), None);
    assert!(state.settings.feedback_is_error);
}

fn summary(id: &str, root: &str, archived: bool, at: i64) -> SessionSummary {
    SessionSummary {
        account: None,
        session_id: id.to_string(),
        title: format!("Chat {id}"),
        workspace_root: root.to_string(),
        autonomy_mode: AutonomyMode::Supervised,
        active_backend: BackendKind::Claude,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        pinned: false,
        archived,
        last_message_at: at,
        created_at: at,
        activity: zeal_protocol::SessionActivity::default(),
    }
}

fn trust_status(root: &str, state: WorkspaceTrustState) -> ServerEvent {
    ServerEvent::WorkspaceTrustStatus {
        workspace_root: root.to_string(),
        state,
        bundle_sha256: None,
        files: Vec::new(),
        notices: Vec::new(),
    }
}

#[test]
fn projects_page_lists_roots_and_reads_trust_without_granting_it() {
    let mut state = GuiState::new(String::new());
    state.apply_event(global_env(ServerEvent::SessionList {
        sessions: vec![
            summary("old", "/work/app", false, 10),
            summary("new", "/work/app", false, 20),
            summary("done", "/work/app", true, 30),
            summary("other", "/home/app", true, 5),
            summary("loose", "", true, 1),
        ],
    }));

    // Duplicate folder names stay separate rows.
    let rows = state.project_rows();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].name.as_str(), rows[0].initial), ("app", 'A'));
    assert_eq!((rows[0].chats, rows[0].archived), (2, 1));
    assert_eq!(rows[0].open_session.as_deref(), Some("new"));
    assert_eq!((rows[1].chats, rows[1].open_session.clone()), (0, None));
    state.projects_page.search = "HOME".to_string();
    assert_eq!(state.project_rows()[0].root, "/home/app");
    state.projects_page.search.clear();

    // Only a folder that is there is asked for its trust state, and nothing is granted.
    assert_eq!(state.start_project_probes(), ["/work/app", "/home/app"]);
    assert!(state.start_project_probes().is_empty(), "already running");
    assert!(matches!(
        state.apply_folder_status("/work/app", FolderStatus::Available),
        Some(ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Path { workspace_root }
        }) if workspace_root == "/work/app"
    ));
    assert_eq!(
        state.apply_folder_status("/home/app", FolderStatus::Missing),
        None
    );

    state.apply_event(global_env(trust_status(
        "/work/app",
        WorkspaceTrustState::Untrusted,
    )));
    // A state replayed from history is old and does not count.
    state.select_session("new".to_string());
    state.apply_event(env(
        "new",
        7,
        trust_status("/work/app", WorkspaceTrustState::Trusted),
    ));
    let rows = state.project_rows();
    assert_eq!(rows[0].trust, Some(WorkspaceTrustState::Untrusted));
    assert_eq!(rows[1].folder, Some(FolderStatus::Missing));

    let dir = tempfile::tempdir().unwrap();
    assert_eq!(probe_folder(dir.path()), FolderStatus::Available);
    assert_eq!(
        probe_folder(&dir.path().join("gone")),
        FolderStatus::Missing
    );
    #[cfg(windows)]
    {
        let free = ('D'..='Z')
            .map(|letter| format!("{letter}:\\"))
            .find(|root| !std::path::Path::new(root).exists())
            .unwrap();
        assert_eq!(
            probe_folder(std::path::Path::new(&format!("{free}app"))),
            FolderStatus::DriveUnavailable
        );
    }
}

#[test]
fn archived_chats_filter_and_project_actions_use_existing_commands() {
    let mut state = GuiState::new(String::new());
    state.apply_event(global_env(ServerEvent::SessionList {
        sessions: vec![
            summary("live", "/work/app", false, 20),
            summary("done", "/work/app", true, 30),
            summary("other", "/home/app", true, 5),
            summary("loose", "", true, 1),
        ],
    }));
    let ids = |state: &GuiState| -> Vec<String> {
        state
            .archived_rows()
            .iter()
            .map(|s| s.session_id.clone())
            .collect()
    };

    assert_eq!(ids(&state), ["done", "other", "loose"]);
    let filters = state.archived_project_filters();
    let labels: Vec<&str> = filters.iter().map(|(_, label)| label.as_str()).collect();
    assert_eq!(labels, ["app (work)", "app (home)", "No project"]);
    state.projects_page.archive_filter = Some(filters[1].0.clone());
    assert_eq!(ids(&state), ["other"]);
    state.projects_page.archive_search = "nothing".to_string();
    assert!(ids(&state).is_empty());
    state.projects_page.archive_search.clear();
    state.projects_page.archive_filter = Some(String::new());
    assert_eq!(ids(&state), ["loose"]);

    // A shared name stays told apart when only one of the two has archived chats.
    state.apply_event(global_env(ServerEvent::SessionList {
        sessions: vec![
            summary("live", "/work/app", false, 20),
            summary("done", "/work/app", true, 30),
            summary("back", "/home/app", false, 5),
        ],
    }));
    assert_eq!(state.archived_project_filters()[0].1, "app (work)");

    // Removing a project from the sidebar archives its chats. Nothing is deleted.
    state.request_hide_project("/work/app");
    assert_eq!(
        state.confirm_pending_action(),
        [ClientCommand::ArchiveSession {
            session_id: "live".to_string(),
            archived: true,
        }]
    );

    // Locating a folder moves every chat there and keeps the sidebar settings.
    state.left_pane.toggle_pin_project("/work/app");
    state.request_relocate_project("/work/app", "/moved/app");
    let moved: Vec<ClientCommand> = ["live", "done"]
        .map(|id| ClientCommand::MoveSessionWorkspace {
            session_id: id.to_string(),
            workspace_root: "/moved/app".to_string(),
        })
        .into();
    assert_eq!(state.confirm_pending_action(), moved);
    assert!(state.left_pane.is_project_pinned("/moved/app"));
    assert!(!state.left_pane.is_project_pinned("/work/app"));
}

#[test]
fn a_project_review_default_survives_set_change_and_remove() {
    use zeal_core::config::{ReviewComparison, ReviewDefaults};
    use zeal_gui::settings_model::SettingsViewState;

    let mut settings = SettingsViewState::default();
    let root = r"C:\code\my app";
    let mut save = |raw: &str, workspace: &str, defaults: &ReviewDefaults| {
        settings.config_loaded = true;
        settings.saving_config = false;
        settings.config_toml = SecretText::new(raw.to_string());
        settings.parsed_config = toml::from_str(raw).expect("valid");
        match settings.build_set_project_review_command(workspace, defaults) {
            Some(ClientCommand::UpdateSettings { raw_toml, .. }) => {
                Ok(raw_toml.expose().to_string())
            }
            _ => Err(settings.feedback_message.clone().unwrap_or_default()),
        }
    };
    let branch = ReviewDefaults {
        comparison: Some(ReviewComparison::Branch),
        base: Some("refs/heads/release".to_string()),
    };
    let set = save(
        "# mine\n[review]\ncomparison = \"working_tree\"\n",
        root,
        &branch,
    )
    .expect("set");
    let parsed: zeal_core::ZealConfig = toml::from_str(&set).expect("valid");
    assert_eq!(parsed.review.projects[root], branch);
    assert!(set.starts_with("# mine\n"));

    // The same folder in another spelling changes the entry and adds no second one.
    let other = if cfg!(windows) {
        "c:/code/My App"
    } else {
        root
    };
    let only_base = ReviewDefaults {
        comparison: None,
        ..branch.clone()
    };
    let changed = save(&set, other, &only_base).expect("change");
    let parsed: zeal_core::ZealConfig = toml::from_str(&changed).expect("valid");
    assert_eq!(parsed.review.projects.len(), 1);
    assert_eq!(parsed.review.projects[root], only_base);

    let removed = save(&changed, root, &ReviewDefaults::default()).expect("remove");
    let parsed: zeal_core::ZealConfig = toml::from_str(&removed).expect("valid");
    assert!(parsed.review.projects.is_empty());

    // Forms that the editor cannot change are refused, never half written.
    for (raw, workspace) in [
        (
            "[review.projects.'C:\\code\\my app']\nbase = \"refs/heads/x\"\n",
            root,
        ),
        ("", r"C:\code\a=b"),
    ] {
        let message = save(raw, workspace, &branch).expect_err(workspace);
        assert!(message.contains("raw config.toml"), "{message}");
    }
    let message = save(
        "[review.projects.'C:\\code\\my app']\nbase = \"refs/heads/x\"\n",
        root,
        &ReviewDefaults::default(),
    )
    .expect_err("a remove that does nothing");
    assert!(message.contains("raw config.toml"), "{message}");
}

#[test]
fn connections_hub_polish_groups_badges_sizing_and_disclosure() {
    use zeal_gui::connections::{
        ConnectionsHubState, dialog_max_height, list_scroll_max_height, should_show_health_badge,
    };
    use zeal_protocol::{
        ConnectionAccessHint, ConnectionEntry, ConnectionHealth, ConnectionKey,
        ConnectionMembership, ConnectionSourceKind,
    };

    fn make_entry(
        source: ConnectionSourceKind,
        id: &str,
        membership: ConnectionMembership,
        health: ConnectionHealth,
    ) -> ConnectionEntry {
        ConnectionEntry {
            key: ConnectionKey {
                source,
                id: id.to_string(),
            },
            name: id.to_string(),
            source,
            scope: ExtensionScope::Plugin,
            membership,
            health,
            access: ConnectionAccessHint::ReadOnly,
            purpose: None,
            target: None,
            mentions: Vec::new(),
            example_mentions: Vec::new(),
            tools: Vec::new(),
            tools_discovered: false,
            requirements: Vec::new(),
            actions: Vec::new(),
            detail: None,
            server_name: None,
        }
    }

    // 1. Visible group collapsing: 0 entries -> no sections.
    let mut hub = ConnectionsHubState::new();
    assert!(hub.filtered_groups().visible_sections().is_empty());

    // 1 available entry -> only Available section.
    let available = make_entry(
        ConnectionSourceKind::BuiltinPreset,
        "github",
        ConnectionMembership::Available,
        ConnectionHealth::Idle,
    );
    hub.entries = vec![available.clone()];
    let one_section = hub.filtered_groups();
    let labels: Vec<&str> = one_section
        .visible_sections()
        .iter()
        .map(|(title, _)| *title)
        .collect();
    assert_eq!(labels, vec!["Available"]);

    // Mixed entries -> all four non-empty sections in display order.
    let connected = make_entry(
        ConnectionSourceKind::InstalledPlugin,
        "tracker",
        ConnectionMembership::Connected,
        ConnectionHealth::Ready,
    );
    let workspace = make_entry(
        ConnectionSourceKind::ProjectMcp,
        "repo-tools",
        ConnectionMembership::Workspace,
        ConnectionHealth::Restricted,
    );
    let invalid = make_entry(
        ConnectionSourceKind::InvalidPlugin,
        "broken",
        ConnectionMembership::NeedsAttention,
        ConnectionHealth::Invalid,
    );
    hub.entries = vec![
        connected.clone(),
        available.clone(),
        workspace.clone(),
        invalid.clone(),
    ];
    let mixed_groups = hub.filtered_groups();
    let mixed_labels: Vec<&str> = mixed_groups
        .visible_sections()
        .iter()
        .map(|(title, _)| *title)
        .collect();
    assert_eq!(
        mixed_labels,
        vec![
            "Connected",
            "Available",
            "Workspace connections · current project",
            "Needs attention",
        ]
    );

    // Search hides groups with no matches.
    hub.set_query("broken".to_string());
    let filtered = hub.filtered_groups();
    let filtered_labels: Vec<&str> = filtered
        .visible_sections()
        .iter()
        .map(|(title, _)| *title)
        .collect();
    assert_eq!(filtered_labels, vec!["Needs attention"]);

    // 2. Redundant Idle badge is suppressed only for unconnected Available entries.
    assert!(!should_show_health_badge(&available));
    for health in [
        ConnectionHealth::Ready,
        ConnectionHealth::Starting,
        ConnectionHealth::NeedsSetup,
        ConnectionHealth::Failed,
        ConnectionHealth::Restricted,
        ConnectionHealth::Invalid,
    ] {
        let e = make_entry(
            ConnectionSourceKind::BuiltinPreset,
            "preset",
            ConnectionMembership::Available,
            health,
        );
        assert!(
            should_show_health_badge(&e),
            "expected badge for Available + {health:?}"
        );
    }
    for membership in [
        ConnectionMembership::Connected,
        ConnectionMembership::Workspace,
        ConnectionMembership::NeedsAttention,
    ] {
        let e = make_entry(
            ConnectionSourceKind::GlobalMcp,
            "srv",
            membership,
            ConnectionHealth::Idle,
        );
        assert!(
            should_show_health_badge(&e),
            "expected badge for {membership:?} + Idle"
        );
    }

    // 3. Manifest folder disclosure defaults closed and resets on close().
    assert!(!hub.manifest_details_open);
    hub.open = true;
    hub.manifest_details_open = true;
    hub.close();
    assert!(!hub.manifest_details_open);
    assert!(!hub.open);

    // 4. Viewport-relative modal and scroll max-height helpers.
    assert_eq!(dialog_max_height(200.0), 260.0);
    assert_eq!(dialog_max_height(600.0), 536.0);
    assert_eq!(dialog_max_height(900.0), 620.0);

    let normal_dlg = dialog_max_height(760.0);
    let small_dlg = dialog_max_height(420.0);
    let tiny_dlg = dialog_max_height(240.0);

    let normal_scroll = list_scroll_max_height(normal_dlg, true, false);
    let normal_scroll_details = list_scroll_max_height(normal_dlg, true, true);
    let normal_scroll_no_search = list_scroll_max_height(normal_dlg, false, false);
    let small_scroll = list_scroll_max_height(small_dlg, true, false);
    let tiny_scroll_details = list_scroll_max_height(tiny_dlg, true, true);

    assert!(normal_scroll > small_scroll);
    assert!(normal_scroll_details < normal_scroll);
    assert!(normal_scroll_no_search > normal_scroll);
    assert!(tiny_scroll_details >= 80.0);
}

#[test]
fn files_preferences_persist_and_reset_in_one_write() {
    let raw =
        "# mine\n[files]\nword_wrap = true\ntab_width = 8\n\n[appearance]\ndensity = \"compact\"\n";
    let mut settings = zeal_gui::settings_model::SettingsViewState::default();
    settings.apply_settings_update(
        SecretText::new(raw.to_string()),
        "sha".to_string(),
        Vec::new(),
        Vec::new(),
        None,
        false,
    );
    assert!(settings.parsed_config.files.word_wrap);
    assert_eq!(settings.parsed_config.files.tab_width, 8);

    let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = settings.build_reset_files_command()
    else {
        panic!("one write");
    };
    assert_eq!(
        raw_toml.expose(),
        "# mine\n[files]\n\n[appearance]\ndensity = \"compact\"\n"
    );
}

#[test]
fn provider_account_and_quota_formatting_distinguishes_routes_and_freshness() {
    use zeal_core::{ProviderId, ZealConfig};
    use zeal_gui::provider_login::{
        account_quota_detail, account_subtitle, cli_billing_note, cli_recovery_copy,
        provider_model_summary, quota_window_accessible_text,
    };
    use zeal_protocol::{
        AdvertisedModel, BackendKind, CliAuthMethod, CliSignIn, ModelCatalog, ProviderAccountInfo,
        ProviderModels, ProviderQuotaStatus, ProviderQuotaWindow,
    };

    let now = 1_760_000_000;
    let sub_account = ProviderAccountInfo {
        masked_identity: "z•••@example.test".to_string(),
        avatar_initial: Some('Z'),
        avatar_tone: 3,
        auth_method: CliAuthMethod::Subscription,
        plan: Some("ChatGPT Plus".to_string()),
        in_use: true,
        quota_status: ProviderQuotaStatus::Reported,
        quota_windows: vec![ProviderQuotaWindow {
            label: "Session".to_string(),
            used_percent: 60,
            window_minutes: Some(300),
            resets_at_unix: Some(now + 7_200),
        }],
        quota_updated_at_unix: Some(now - 10),
    };
    assert_eq!(
        account_subtitle(&sub_account),
        "Subscription · ChatGPT Plus"
    );
    assert_eq!(
        quota_window_accessible_text(&sub_account.quota_windows[0], now),
        "Session: 60% used (40% remaining) · Resets in 2h"
    );
    assert_eq!(
        account_quota_detail(&sub_account, now).as_deref(),
        Some("Resets in 2h · Updated just now")
    );

    // CLI API-key mode clearly separates API billing from subscription limits.
    let api_cli_account = ProviderAccountInfo {
        masked_identity: "API key".to_string(),
        avatar_initial: Some('A'),
        avatar_tone: 0,
        auth_method: CliAuthMethod::ApiKey,
        plan: None,
        in_use: true,
        quota_status: ProviderQuotaStatus::Unavailable,
        quota_windows: Vec::new(),
        quota_updated_at_unix: None,
    };
    assert_eq!(
        account_subtitle(&api_cli_account),
        "CLI API key · Billed separately"
    );
    assert!(
        account_quota_detail(&api_cli_account, now)
            .expect("detail")
            .contains("Separate from subscription limits")
    );
    assert!(
        cli_billing_note(Some(CliSignIn::SignedIn {
            method: CliAuthMethod::ApiKey
        }))
        .contains("separate API charges")
    );

    // Signed-out recovery copy matches compact header expectation.
    let (msg, btn) = cli_recovery_copy(Some(CliSignIn::SignedOut), false);
    assert_eq!(msg, "Installed · Sign in to discover models");
    assert_eq!(btn, "Sign in");

    // Model summary reports default model, count and stale state.
    let models = vec![ProviderModels {
        backend: BackendKind::Codex,
        llm_provider: None,
        account: None,
        catalog: ModelCatalog::Stale {
            models: vec![AdvertisedModel {
                id: "gpt-5.4".to_string(),
                display_name: "GPT-5.4".to_string(),
                description: String::new(),
                is_default: true,
                reasoning_efforts: Vec::new(),
                default_reasoning_effort: None,
                input_modalities: Vec::new(),
                context_window_tokens: None,
            }],
        },
    }];
    assert_eq!(
        provider_model_summary(&ProviderId::Codex, &ZealConfig::default(), &models).as_deref(),
        Some("GPT-5.4 · 1 model · Stale")
    );
}

#[test]
fn terminal_and_desktop_preferences_update_live_and_preserve_safety() {
    use zeal_core::{SendShortcut, SidebarGrouping, TerminalCursorStyle};
    use zeal_gui::actions::{ComposerEnterAction, classify_composer_enter};
    use zeal_gui::terminal_model::TerminalScreen;
    use zeal_protocol::{DetectedShell, SessionSummary};

    // 1. Composer & Side Chat Enter / Ctrl+Enter / Shift+Enter / IME safety.
    assert_eq!(
        classify_composer_enter(SendShortcut::Enter, false, false, false, false, false),
        ComposerEnterAction::Submit
    );
    assert_eq!(
        classify_composer_enter(SendShortcut::Enter, true, false, false, false, false),
        ComposerEnterAction::Newline
    );
    assert_eq!(
        classify_composer_enter(SendShortcut::Enter, false, false, false, true, false),
        ComposerEnterAction::Ignore
    );
    assert_eq!(
        classify_composer_enter(SendShortcut::CtrlEnter, false, false, false, false, false),
        ComposerEnterAction::Newline
    );
    assert_eq!(
        classify_composer_enter(SendShortcut::CtrlEnter, true, false, false, false, false),
        ComposerEnterAction::Newline
    );
    assert_eq!(
        classify_composer_enter(SendShortcut::CtrlEnter, false, true, false, false, false),
        ComposerEnterAction::Submit
    );
    assert_eq!(
        classify_composer_enter(SendShortcut::CtrlEnter, false, true, false, true, false),
        ComposerEnterAction::Ignore
    );

    // 2. Terminal scrollback limit clamps live without dropping screen content.
    let mut screen = TerminalScreen::with_scrollback(4, 20, 50);
    for i in 0..30 {
        screen.process_bytes(format!("line {i}\r\n").as_bytes());
    }
    assert!(screen.scrollback_len() > 10);
    screen.scroll_up(100);
    assert!(screen.scroll_offset() > 5);
    screen.set_scrollback_limit(5);
    assert_eq!(screen.scrollback_limit(), 5);
    assert!(screen.scrollback_len() <= 5);
    assert!(screen.scroll_offset() <= 5);

    // 3. SettingsReloaded applies live terminal font size, cursor style, scrollback,
    //    and unavailable-shell detection without dropping open terminals.
    let mut state = GuiState::new("E:\\workspace\\zeal".to_string());
    state.right_pane.open_terminal("sess-1", 24, 80);
    state.apply_event(global_env(ServerEvent::TerminalInfo {
        detected_shells: vec![DetectedShell {
            id: "powershell".to_string(),
            label: "Windows PowerShell".to_string(),
            path: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
        }],
        default_shell_label: "Command Prompt (cmd.exe)".to_string(),
    }));
    let raw = r#"
[terminal]
shell = "missing-shell"
font_size = 16
cursor_style = "bar"
scrollback_lines = 500

[desktop]
send_shortcut = "ctrl_enter"
compact_tool_summaries = true
close_right_pane_on_last_tab = false
sidebar_grouping = "recent_activity"
hide_completed_chats = true

[notifications]
only_when_unfocused = true
"#;
    state.apply_event(global_env(ServerEvent::SettingsReloaded {
        raw_toml: SecretText::new(raw),
        sha256: "abc".to_string(),
        provider_keys: Vec::new(),
        available_backends: Vec::new(),
        restart_required: Vec::new(),
        problem: None,
        sandbox_support: Default::default(),
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    }));
    assert_eq!(state.terminal_mono_px(), 16.0);
    assert_eq!(
        state.settings.parsed_config.terminal.cursor_style,
        TerminalCursorStyle::Bar
    );
    assert_eq!(
        state
            .right_pane
            .terminal_for_session("sess-1")
            .expect("term")
            .scrollback_limit(),
        500
    );
    assert_eq!(
        state.settings.unavailable_configured_shell(),
        Some("missing-shell")
    );
    assert_eq!(state.settings.selected_shell_label(), "missing-shell");
    let choices = state.settings.shell_choices();
    assert_eq!(choices.len(), 2);
    assert_eq!(choices[0].label, "System default");
    assert_eq!(choices[0].id, None);
    assert!(!choices[0].selected);
    assert_eq!(choices[1].label, "Windows PowerShell");
    assert_eq!(choices[1].id.as_deref(), Some("powershell"));
    assert!(!choices[1].selected);

    state.settings.parsed_config.terminal.shell = None;
    assert_eq!(state.settings.unavailable_configured_shell(), None);
    assert_eq!(state.settings.selected_shell_label(), "System default");
    let choices = state.settings.shell_choices();
    assert!(choices[0].selected);
    assert!(!choices[1].selected);

    state.settings.parsed_config.terminal.shell = Some("POWERSHELL".to_string());
    assert_eq!(state.settings.unavailable_configured_shell(), None);
    assert_eq!(state.settings.selected_shell_label(), "Windows PowerShell");
    let choices = state.settings.shell_choices();
    assert!(!choices[0].selected);
    assert!(choices[1].selected);
    assert_eq!(
        state.settings.parsed_config.desktop.sidebar_grouping,
        SidebarGrouping::RecentActivity
    );
    assert!(
        !state
            .settings
            .parsed_config
            .desktop
            .close_right_pane_on_last_tab
    );

    // 4. Hide completed chats keeps pinned, active, running, failed, and approval-waiting chats.
    let mk_session = |id: &str, pinned: bool, ts: i64| SessionSummary {
        account: None,
        session_id: id.to_string(),
        title: id.to_string(),
        workspace_root: "E:\\workspace\\zeal".to_string(),
        autonomy_mode: AutonomyMode::Supervised,
        active_backend: BackendKind::Echo,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        pinned,
        archived: false,
        last_message_at: ts,
        created_at: ts,
        activity: zeal_protocol::SessionActivity::default(),
    };
    state.active_session_id = Some("active".to_string());
    state.running_sessions.insert("running".to_string());
    state.failed_sessions.insert("failed".to_string());
    state.approval_sessions.insert("approval".to_string());

    let sessions = vec![
        mk_session("completed", false, 100),
        mk_session("pinned", true, 90),
        mk_session("active", false, 80),
        mk_session("running", false, 70),
        mk_session("failed", false, 60),
        mk_session("approval", false, 50),
    ];
    assert!(!state.session_visible_when_hiding_completed(&sessions[0]));
    for s in &sessions[1..] {
        assert!(
            state.session_visible_when_hiding_completed(s),
            "expected {} to remain reachable",
            s.session_id
        );
    }
    let recent = state
        .left_pane
        .unpinned_sessions_by_recent_activity(&sessions, |s| {
            state.session_visible_when_hiding_completed(s)
        });
    let recent_ids: Vec<&str> = recent.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(recent_ids, vec!["active", "running", "failed", "approval"]);

    // 5. New Settings rows are searchable.
    assert!(
        SettingsSection::results("scrollback")
            .iter()
            .any(|(sec, _)| *sec == SettingsSection::Terminal)
    );
    assert!(
        SettingsSection::results("background")
            .iter()
            .any(|(sec, _)| *sec == SettingsSection::Notifications)
    );
    assert!(
        SettingsSection::results("compact tool")
            .iter()
            .any(|(sec, _)| *sec == SettingsSection::General)
    );
}

#[test]
fn accounts_are_added_and_removed_through_the_saved_settings() {
    use zeal_protocol::BackendKind;

    let mut settings = zeal_gui::settings_model::SettingsViewState::default();
    let apply = |settings: &mut zeal_gui::settings_model::SettingsViewState, raw: &str| {
        settings.apply_settings_update(
            SecretText::new(raw.to_string()),
            "sha".to_string(),
            Vec::new(),
            Vec::new(),
            None,
            false,
        );
    };
    apply(&mut settings, "# mine\n");

    settings.begin_account_form(BackendKind::Claude);
    settings.account_form.name = "Work".to_string();
    let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = settings.build_add_account_command()
    else {
        panic!("one write");
    };
    assert!(raw_toml.expose().starts_with("# mine\n"));
    assert!(raw_toml.expose().contains(".claude-work"));
    // The form stays until the saved settings list the account.
    assert!(settings.account_form.backend.is_some());
    apply(&mut settings, raw_toml.expose());
    assert!(settings.account_form.backend.is_none());

    let Some(ClientCommand::UpdateSettings { raw_toml, .. }) =
        settings.build_remove_account_command(BackendKind::Claude, "Work")
    else {
        panic!("one write");
    };
    assert!(!raw_toml.expose().contains("Work"));
}

#[test]
fn extension_pages_filter_independently_and_github_excludes_credentials() {
    use zeal_protocol::GitHubAccountSummary;

    let mut state = GuiState::new(String::new());
    // Independent search buffers across all five extension pages.
    state.settings.skills_search = "rust".to_string();
    state.settings.plugins_search = "linear".to_string();
    state.settings.mcp_search = "sqlite".to_string();
    state.settings.hooks_search = "pre_tool".to_string();
    state.settings.github_search = "acme".to_string();

    assert!(
        state
            .settings
            .clear_extension_search(SettingsFocus::GitHubSearch)
    );
    assert!(state.settings.github_search.is_empty());
    assert_eq!(state.settings.skills_search, "rust");
    assert_eq!(state.settings.plugins_search, "linear");
    assert_eq!(state.settings.mcp_search, "sqlite");
    assert_eq!(state.settings.hooks_search, "pre_tool");

    assert!(
        state
            .settings
            .clear_extension_search(SettingsFocus::SkillsSearch)
    );
    assert!(state.settings.skills_search.is_empty());
    assert_eq!(state.settings.plugins_search, "linear");

    assert!(
        !state
            .settings
            .clear_extension_search(SettingsFocus::SectionSearch)
    );

    // Skills filter: name, description/detail, scope.
    let skill = SkillInfo {
        name: "rust-fmt".to_string(),
        description: "Format code".to_string(),
        detail: Some("Runs cargo fmt".to_string()),
        scope: ExtensionScope::Global,
        state: SkillState::Active,
        path: "/skills/rust-fmt/SKILL.md".to_string(),
        bytes: 120,
    };
    assert!(skill_matches_filter(&skill, ""));
    assert!(skill_matches_filter(&skill, "RUST"));
    assert!(skill_matches_filter(&skill, "cargo fmt"));
    assert!(skill_matches_filter(&skill, "global"));
    assert!(!skill_matches_filter(&skill, "python"));

    // Plugins filter: name, source, scope, purpose, target, tools.
    let plugin_tools = vec!["list_issues".to_string(), "create_pr".to_string()];
    assert!(plugin_matches_filter(
        "Linear",
        "Plugin",
        "Global",
        Some("Track team issues"),
        Some("https://mcp.linear.test"),
        &plugin_tools,
        "create_pr"
    ));
    assert!(plugin_matches_filter(
        "Linear",
        "Plugin",
        "Global",
        Some("Track team issues"),
        Some("https://mcp.linear.test"),
        &plugin_tools,
        "plugin"
    ));
    assert!(!plugin_matches_filter(
        "Linear",
        "Plugin",
        "Global",
        Some("Track team issues"),
        Some("https://mcp.linear.test"),
        &plugin_tools,
        "jira"
    ));

    // MCP filter: name, target, scope, tools.
    let mcp = McpServerInfo {
        name: "db-server".to_string(),
        scope: ExtensionScope::Project,
        state: McpServerState::Ready,
        target: "npx sqlite-mcp".to_string(),
        tools: vec!["query_sql".to_string()],
        variables: vec!["DB_TOKEN".to_string()],
        detail: None,
    };
    assert!(mcp_matches_filter(&mcp, "db-server"));
    assert!(mcp_matches_filter(&mcp, "sqlite"));
    assert!(mcp_matches_filter(&mcp, "project"));
    assert!(mcp_matches_filter(&mcp, "query_sql"));
    assert!(!mcp_matches_filter(&mcp, "DB_TOKEN"));
    assert!(!mcp_matches_filter(&mcp, "postgres"));

    // Hooks filter: stage name, description, scope note.
    assert!(hook_stage_matches_filter(
        "pre_tool",
        "Runs before a tool call executes.",
        "Global or trusted repo",
        "PRE_TOOL"
    ));
    assert!(hook_stage_matches_filter(
        "pre_tool",
        "Runs before a tool call executes.",
        "Global or trusted repo",
        "trusted repo"
    ));
    assert!(!hook_stage_matches_filter(
        "pre_tool",
        "Runs before a tool call executes.",
        "Global or trusted repo",
        "on_stop"
    ));

    // GitHub account filter: safe visible metadata only, never credentials or error text.
    *state.settings.github_read_token_draft.as_mut_string() = "ghp_super_secret_read".to_string();
    *state.settings.github_write_token_draft.as_mut_string() = "ghp_super_secret_write".to_string();
    let account = GitHubAccountSummary {
        read_verified_at_unix: None,
        write_verified_at_unix: None,
        account_id: "internal-id".to_string(),
        label: "Work Review".to_string(),
        read_configured: true,
        read_login: Some("octocat".to_string()),
        write_configured: true,
        write_login: Some("octocat".to_string()),
        identity_matched: true,
        write_repos: vec!["acme/web-app".to_string()],
        disconnected: false,
        last_error: Some("secret-err-payload".to_string()),
    };
    assert!(!github_account_matches_filter(&account, "internal-id"));
    assert!(github_account_matches_filter(&account, ""));
    assert!(github_account_matches_filter(&account, "work review"));
    assert!(github_account_matches_filter(&account, "octocat"));
    assert!(github_account_matches_filter(&account, "acme/web-app"));
    assert!(github_account_matches_filter(&account, "connected"));
    assert!(github_account_matches_filter(&account, "identity matched"));
    assert!(!github_account_matches_filter(
        &account,
        "ghp_super_secret_read"
    ));
    assert!(!github_account_matches_filter(
        &account,
        "ghp_super_secret_write"
    ));
    assert!(!github_account_matches_filter(
        &account,
        "secret-err-payload"
    ));
    assert!(!github_account_matches_filter(&account, "unmatched"));

    // Disconnected / unverified write login must not leak through login matching.
    let mismatch = GitHubAccountSummary {
        read_verified_at_unix: None,
        write_verified_at_unix: None,
        account_id: "alt".to_string(),
        label: "Alt".to_string(),
        read_configured: false,
        read_login: Some("stale-reader".to_string()),
        write_configured: true,
        write_login: Some("other-writer".to_string()),
        identity_matched: false,
        write_repos: Vec::new(),
        disconnected: true,
        last_error: None,
    };
    assert!(github_account_matches_filter(&mismatch, "disconnected"));
    assert!(github_account_matches_filter(
        &mismatch,
        "identity mismatch"
    ));
    assert!(!github_account_matches_filter(&mismatch, "stale-reader"));
    assert!(!github_account_matches_filter(&mismatch, "other-writer"));

    // GitHub settings row filter checks visible labels/descriptions only.
    assert!(github_setting_matches_filter(
        "Repository write allowlist (owner/repo)",
        "Paste owner/repo to grant create, update, or merge on that repository.",
        "allowlist"
    ));
    assert!(!github_setting_matches_filter(
        "Read-only token (checks, logs, discussion)",
        "Grant: Pull requests (read), Checks (read), Actions (read).",
        "ghp_super_secret_read"
    ));
}

#[test]
fn settings_nav_rail_width_and_scroll_math_cover_long_labels_and_search() {
    assert_eq!(NAV_LABEL_FONT_SIZE, 15.0);
    assert_eq!(nav_rail_width(720.0), NAV_RAIL_MIN_WIDTH);
    assert_eq!(nav_rail_width(1000.0), 250.0);
    assert_eq!(nav_rail_width(1440.0), NAV_RAIL_MAX_WIDTH);

    // Non-search mode includes group headings before each section.
    assert_eq!(
        nav_scroll_child_index("", SettingsSection::General, SettingsFocus::None, 0, false),
        Some(1)
    );
    let history_idx = SettingsSection::ALL
        .iter()
        .position(|s| *s == SettingsSection::History)
        .unwrap();
    let expected_headings = 1 + SettingsSection::ALL
        .windows(2)
        .take(history_idx)
        .filter(|pair| pair[0].group() != pair[1].group())
        .count();
    assert_eq!(
        nav_scroll_child_index("", SettingsSection::History, SettingsFocus::None, 0, false),
        Some(history_idx + expected_headings)
    );

    // When Raw config.toml editor is open without search focus, do not hijack rail scroll.
    assert_eq!(
        nav_scroll_child_index("", SettingsSection::General, SettingsFocus::None, 0, true),
        None
    );
    assert_eq!(
        nav_scroll_child_index(
            "",
            SettingsSection::General,
            SettingsFocus::SectionSearch,
            2,
            true
        ),
        Some(3)
    );

    // Active search omits headings, includes Raw config.toml match row, and clamps bounds.
    assert!(raw_match_query("raw"));
    let raw_hits = SettingsSection::results("raw").len();
    assert_eq!(
        nav_scroll_child_index(
            "raw",
            SettingsSection::General,
            SettingsFocus::SectionSearch,
            raw_hits,
            false
        ),
        Some(raw_hits)
    );
    assert_eq!(
        nav_scroll_child_index(
            "raw",
            SettingsSection::General,
            SettingsFocus::SectionSearch,
            raw_hits + 99,
            false
        ),
        Some(raw_hits)
    );
    assert_eq!(
        nav_scroll_child_index(
            "zzzz-no-such-setting",
            SettingsSection::General,
            SettingsFocus::SectionSearch,
            5,
            false
        ),
        Some(0)
    );

    // Browsing anchors remain intact after footnote repositioning (#321).
    let browsing_hits = SettingsSection::results("origins");
    assert!(browsing_hits.contains(&(SettingsSection::BrowserPreview, Some("Allowed origins"))));
    assert!(browsing_hits.contains(&(SettingsSection::BrowserPreview, Some("Blocked origins"))));
}
