use super::{
    disclosure_row, empty_card_row, group_label, grouped_card, inline_search_bar, option_pill,
    row_divider, section_heading, segment_pill, segmented_group, setting_row, status_badge,
    toggle_switch,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::sandbox_settings::network_note;
use crate::settings_model::SettingsFocus;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{
    AutonomyMode, ClientCommand, PermissionDecision, SandboxMode, WorkspaceTrustState,
};

pub(super) fn render_permissions_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let cfg = &settings.parsed_config;

    let is_yolo = cfg.permissions.default_mode == AutonomyMode::Yolo;
    let is_sandbox_off = cfg.sandbox.mode == SandboxMode::Off;

    let (trust_label, trust_fg, trust_bg, trust_note) = match app.state.trust_banner.as_ref() {
        Some(banner) => {
            let ws = app
                .state
                .shown_name(&sanitize_single_line(&banner.workspace_root));
            match banner.state {
                WorkspaceTrustState::Trusted => (
                    "Trusted",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                    format!("{ws} matches its hash-pinned trust record."),
                ),
                WorkspaceTrustState::NotRequired => (
                    "Standard",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                    format!("{ws} has no repo-local executable config."),
                ),
                WorkspaceTrustState::Untrusted => (
                    "Untrusted · Plan only",
                    tokens.warning,
                    tokens.status_warning_bg,
                    format!("{ws} is restricted to Plan mode until reviewed and trusted."),
                ),
                WorkspaceTrustState::Changed => (
                    "Changed · Plan only",
                    tokens.warning,
                    tokens.status_warning_bg,
                    format!("{ws} config changed after trust; restricted to Plan mode."),
                ),
                WorkspaceTrustState::Invalid => (
                    "Invalid · Plan only",
                    tokens.danger,
                    tokens.status_danger_bg,
                    format!("{ws} config cannot be parsed; restricted to Plan mode."),
                ),
            }
        }
        None => (
            "Unreported",
            tokens.text_secondary,
            tokens.surface_subtle,
            "Open a workspace session to inspect repo trust status.".to_string(),
        ),
    };

    let (mode_label, mode_fg, mode_bg, mode_note) = match cfg.permissions.default_mode {
        AutonomyMode::Plan => (
            "Plan",
            tokens.text_primary,
            tokens.surface_subtle,
            "Read-only planning; agents cannot edit files or run modifying commands.",
        ),
        AutonomyMode::Supervised => (
            "Supervised",
            tokens.status_ready_text,
            tokens.status_ready_bg,
            "Agents ask for approval before editing files or running shell commands.",
        ),
        AutonomyMode::AutoWorkspace => (
            "Auto",
            tokens.accent_text,
            tokens.accent_soft,
            "Routine workspace edits proceed automatically; sensitive actions still prompt.",
        ),
        AutonomyMode::Yolo => (
            "YOLO",
            tokens.danger,
            tokens.status_danger_bg,
            "Bypasses approval prompts. Agents may edit files and run commands without asking.",
        ),
    };

    let (sb_label, sb_fg, sb_bg, sb_note) = match cfg.sandbox.mode {
        SandboxMode::Off => (
            "Sandbox Off",
            tokens.warning,
            tokens.status_warning_bg,
            "Commands run without OS filesystem isolation.",
        ),
        SandboxMode::WorkspaceWrite => (
            "Workspace Write",
            tokens.status_ready_text,
            tokens.status_ready_bg,
            "Agent commands may write inside the workspace and isolated temp dirs.",
        ),
        SandboxMode::ReadOnly => (
            "Read Only",
            tokens.status_ready_text,
            tokens.status_ready_bg,
            "Agent commands have read-only filesystem access.",
        ),
    };

    let summary_border = if is_yolo {
        tokens.danger
    } else if is_sandbox_off {
        tokens.warning
    } else {
        tokens.border_hairline
    };

    let summary_icon = if is_yolo {
        Icon::ShieldExclamationPoint
    } else if is_sandbox_off {
        Icon::TriangleExclamationPoint
    } else {
        Icon::ShieldCheck
    };

    let summary_icon_color = if is_yolo {
        tokens.danger
    } else if is_sandbox_off {
        tokens.warning
    } else {
        tokens.status_ready_text
    };

    let summary_card = div()
        .w_full()
        .rounded(px(radius::CARD))
        .border_1()
        .border_color(ThemeTokens::color(summary_border))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(14.0))
                .py(px(11.0))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(lucide_icon(summary_icon, 15.0, summary_icon_color))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Effective policy & trust"),
                        ),
                )
                .when(is_yolo, |row| {
                    row.child(status_badge(
                        "High risk: YOLO active",
                        tokens.danger,
                        tokens.status_danger_bg,
                    ))
                })
                .when(!is_yolo && is_sandbox_off, |row| {
                    row.child(status_badge(
                        "Reduced isolation",
                        tokens.warning,
                        tokens.status_warning_bg,
                    ))
                }),
        )
        .child(row_divider(tokens))
        .child(summary_row(
            "Workspace trust",
            trust_label,
            trust_fg,
            trust_bg,
            &trust_note,
            tokens,
        ))
        .child(row_divider(tokens))
        .child(summary_row(
            "Autonomy mode",
            mode_label,
            mode_fg,
            mode_bg,
            mode_note,
            tokens,
        ))
        .child(row_divider(tokens))
        .child(summary_row(
            "OS sandbox",
            sb_label,
            sb_fg,
            sb_bg,
            sb_note,
            tokens,
        ));

    let mut mode_row = segmented_group(tokens);
    for (idx, (label, val, is_active)) in [
        (
            "Plan",
            "{ type = \"plan\" }",
            cfg.permissions.default_mode == AutonomyMode::Plan,
        ),
        (
            "Supervised",
            "{ type = \"supervised\" }",
            cfg.permissions.default_mode == AutonomyMode::Supervised,
        ),
        (
            "Auto",
            "{ type = \"auto_workspace\" }",
            cfg.permissions.default_mode == AutonomyMode::AutoWorkspace,
        ),
        (
            "YOLO",
            "{ type = \"yolo\" }",
            cfg.permissions.default_mode == AutonomyMode::Yolo,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        mode_row = mode_row.child(
            segment_pill(("perm-mode", idx), label, is_active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("permissions", "default_mode", val, cx);
                },
            )),
        );
    }

    let mut sandbox_row = segmented_group(tokens);
    for (idx, (label, val, is_active)) in [
        ("Off", "\"off\"", cfg.sandbox.mode == SandboxMode::Off),
        (
            "Workspace Write",
            "\"workspace_write\"",
            cfg.sandbox.mode == SandboxMode::WorkspaceWrite,
        ),
        (
            "Read Only",
            "\"read_only\"",
            cfg.sandbox.mode == SandboxMode::ReadOnly,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        sandbox_row = sandbox_row.child(
            segment_pill(("sb-mode", idx), label, is_active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("sandbox", "mode", val, cx);
                },
            )),
        );
    }

    let allow_net = cfg.sandbox.allow_network;
    let filter_lower = settings.audit_filter.trim().to_lowercase();

    let mut audit_card =
        grouped_card(tokens).child(div().px_2p5().py_2().child(inline_search_bar(
            app,
            "audit-filter-input",
            &settings.audit_filter,
            "Filter audit log by tool, backend, or rule…",
            SettingsFocus::AuditFilter,
            tokens,
            cx,
        )));

    let filtered_audit: Vec<_> = settings
        .audit_log
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            if filter_lower.is_empty() {
                return true;
            }
            entry.tool_name.to_lowercase().contains(&filter_lower)
                || entry.backend.to_lowercase().contains(&filter_lower)
                || entry.rule_matched.to_lowercase().contains(&filter_lower)
        })
        .take(50)
        .collect();

    if filtered_audit.is_empty() {
        audit_card = audit_card.child(row_divider(tokens)).child(empty_card_row(
            Icon::Search,
            "No matching audit entries",
            Some("Refresh the log or adjust the filter query."),
            tokens,
        ));
    } else {
        for (idx, entry) in filtered_audit {
            let (dec_label, dec_fg, dec_bg) = match entry.decision {
                PermissionDecision::AllowOnce => (
                    "Allow Once",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                ),
                PermissionDecision::AllowSession => (
                    "Allow Session",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                ),
                PermissionDecision::Deny => ("Deny", tokens.danger, tokens.status_danger_bg),
            };
            let detail_key = format!("audit:{idx}:{}", entry.id);
            let is_expanded = settings.is_detail_expanded(&detail_key);
            let detail_key_click = detail_key.clone();
            let rule_text = app.state.shown(&sanitize_single_line(&entry.rule_matched));
            let args_text = app.state.shown(&sanitize_single_line(&entry.args_json));
            let preview = format!("rule: {rule_text} · args: {args_text}");

            audit_card = audit_card.child(row_divider(tokens)).child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px(px(12.0))
                            .pt(px(9.0))
                            .pb(px(2.0))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(font_size::TRIGGER))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(format!(
                                        "{} · {}",
                                        sanitize_single_line(&entry.backend),
                                        sanitize_single_line(&entry.tool_name)
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(status_badge(dec_label, dec_fg, dec_bg))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(sanitize_single_line(&entry.decided_by)),
                                    ),
                            ),
                    )
                    .child(
                        disclosure_row(
                            ("audit-detail-toggle", idx),
                            if is_expanded {
                                "Hide rule & arguments"
                            } else {
                                "Rule & arguments"
                            },
                            Some(&preview),
                            is_expanded,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.state.settings.toggle_detail(&detail_key_click);
                            cx.notify();
                        })),
                    )
                    .when(is_expanded, |el| {
                        el.child(
                            div()
                                .mx_3()
                                .mb_2p5()
                                .p_2p5()
                                .rounded(px(radius::CONTROL))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child("Matched rule"),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(MONO_FONT)
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .child(rule_text),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child("Redacted arguments"),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(MONO_FONT)
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .child(args_text),
                                        ),
                                ),
                        )
                    }),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Permissions & Sandbox",
            "Authoritative permission policy, OS sandbox settings, and redacted audit log.",
            tokens,
        ))
        .child(summary_card)
        .child(group_label("Policy & sandbox", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Default autonomy mode",
                    Some("Controls whether agents ask before editing files or running commands."),
                    mode_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "OS sandbox mode",
                    Some("Process-level filesystem isolation for agent commands."),
                    sandbox_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Sandbox network access",
                    Some("Allow outbound network requests from sandboxed shells."),
                    toggle_switch(("sb-net", 0), allow_net, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if allow_net { "false" } else { "true" };
                            app.set_config_value("sandbox", "allow_network", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .children(sandbox_rows(app, tokens, cx))
                .child(
                    div()
                        .px_4()
                        .py_2p5()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!(
                            "Allowlist: {} rule(s) · Denylist: {} rule(s) · Protected globs: {} (edit lists in Raw config.toml)",
                            cfg.permissions.shell_allowlist.len(),
                            cfg.permissions.shell_denylist.len(),
                            cfg.permissions.extra_protected_globs.len()
                        )),
                ),
        )
        .child(
            super::search_row(app, "Permission audit log", tokens)
                .px(px(16.0))
                .pt_2()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(font_size::SECTION_HEADER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Permission audit log"),
                )
                .child(
                    option_pill(("audit-refresh", 0), "Refresh", false, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::GetAuditLog {
                                session_id: None,
                                limit: 100,
                            });
                            cx.notify();
                        }),
                    ),
                ),
        )
        .child(audit_card)
}

fn summary_row(
    label: &'static str,
    badge: &'static str,
    badge_fg: u32,
    badge_bg: u32,
    note: &str,
    tokens: &ThemeTokens,
) -> gpui::Div {
    div()
        .px(px(14.0))
        .py(px(9.0))
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w(px(180.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(note.to_string()),
                ),
        )
        .child(status_badge(badge, badge_fg, badge_bg))
}

/// The host list, what of it is enforced, and the settings that only one system has.
fn sandbox_rows(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Vec<gpui::AnyElement> {
    let settings = &app.state.settings;
    let sandbox = &settings.parsed_config.sandbox;
    let focused = settings.focus == SettingsFocus::AllowlistHost;
    let empty = settings.host_input.is_empty();

    let input = div()
        .id("sandbox-host-input")
        .cursor_text()
        .w(px(220.0))
        .h(px(30.0))
        .px_2p5()
        .rounded(px(radius::CONTROL))
        .when(focused, |field| {
            field
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_focus))
        })
        .bg(ThemeTokens::color(tokens.surface_canvas))
        .flex()
        .items_center()
        .text_xs()
        .text_color(ThemeTokens::color(if empty {
            tokens.text_muted
        } else {
            tokens.text_primary
        }))
        .when(focused && empty, |row| {
            row.child(caret_bar(app.caret_visible, 13.0, tokens))
        })
        .child(if empty {
            "example.com".to_string()
        } else {
            sanitize_single_line(&settings.host_input)
        })
        .when(focused && !empty, |row| {
            row.child(caret_bar(app.caret_visible, 13.0, tokens))
        })
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.state.settings.focus = SettingsFocus::AllowlistHost;
            cx.notify();
        }));

    let mut rows = vec![
        setting_row(
            app,
            "Network allowlist",
            Some("The only hosts that sandboxed processes may reach. Empty: no limit. Include your agents' providers."),
            div().flex().items_center().gap_2().child(input).child(
                option_pill(("sb-host-add", 0), "Add", false, tokens)
                    .on_click(cx.listener(|app, _ev, _w, cx| app.add_allowlist_host(cx))),
            ),
            tokens,
        )
        .into_any_element(),
    ];
    for (idx, host) in sandbox.network_allowlist.iter().enumerate() {
        let entry = host.clone();
        rows.push(
            div()
                .px_4()
                .py_1p5()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_single_line(host)),
                )
                .child(
                    option_pill(("sb-host-remove", idx), "Remove", false, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| app.remove_allowlist_host(&entry, cx)),
                    ),
                )
                .into_any_element(),
        );
    }
    if let Some(support) = &settings.sandbox_support {
        rows.push(
            div()
                .px_4()
                .py_2p5()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(format!(
                    "{} Hooks, language servers and Zeal's own requests are not covered.",
                    network_note(support, sandbox)
                ))
                .into_any_element(),
        );
    }
    rows.push(row_divider(tokens).into_any_element());

    if cfg!(target_os = "linux") {
        let mut filter_row = segmented_group(tokens);
        for (idx, (label, value)) in [
            ("Automatic", None),
            ("On", Some(true)),
            ("Off", Some(false)),
        ]
        .into_iter()
        .enumerate()
        {
            let active = sandbox.syscall_filter == value;
            filter_row = filter_row.child(
                segment_pill(("sb-filter", idx), label, active, tokens).on_click(cx.listener(
                    move |app, _ev, _w, cx| match value {
                        Some(on) => {
                            let literal = if on { "true" } else { "false" };
                            app.set_config_value("sandbox", "syscall_filter", literal, cx);
                        }
                        None => app.remove_config_key("sandbox", "syscall_filter", cx),
                    },
                )),
            );
        }
        rows.push(
            setting_row(
                app,
                "System call filter",
                Some("Blocks debugging, mounting and similar calls. Off for debuggers."),
                filter_row,
                tokens,
            )
            .into_any_element(),
        );
        rows.push(row_divider(tokens).into_any_element());
    }

    // Elsewhere it refuses every sandboxed process, so it is shown there only to turn it off.
    if cfg!(windows) || sandbox.app_container {
        let contained = sandbox.app_container;
        rows.push(
            setting_row(
                app,
                "Windows AppContainer (experimental)",
                Some("Experimental (external-agent combinations are unverified). Limits network and writes. Git and Git Bash do not work in it on Windows 10, and the terminal is refused. Changes file permissions; `zeal sandbox revoke` removes them."),
                toggle_switch(("sb-container", 0), contained, tokens).on_click(cx.listener(
                    move |app, _ev, _w, cx| {
                        let next = if contained { "false" } else { "true" };
                        app.set_config_value("sandbox", "app_container", next, cx);
                    },
                )),
                tokens,
            )
            .into_any_element(),
        );
        rows.push(row_divider(tokens).into_any_element());
    }
    rows
}
