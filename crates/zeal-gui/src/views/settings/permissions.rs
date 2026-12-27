use super::{
    group_label, grouped_card, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, toggle_switch,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::SettingsFocus;
use crate::theme::ThemeTokens;
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{AutonomyMode, ClientCommand, PermissionDecision, SandboxMode};

pub(super) fn render_permissions_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let cfg = &settings.parsed_config;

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
    let audit_focused = settings.focus == SettingsFocus::AuditFilter;

    let mut audit_card = grouped_card(tokens).child(
        div().px_4().py_2p5().child(
            div()
                .id("audit-filter-input")
                .cursor_text()
                .px_2p5()
                .py_1p5()
                .rounded_lg()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.bg_canvas))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .text_color(ThemeTokens::color(if settings.audit_filter.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .child(lucide_icon(Icon::Search, 12.0, tokens.text_muted))
                .when(audit_focused && settings.audit_filter.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .child(if settings.audit_filter.is_empty() {
                    "Filter audit log by tool, backend, or rule…".to_string()
                } else {
                    sanitize_single_line(&settings.audit_filter)
                })
                .when(audit_focused && !settings.audit_filter.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.settings.focus = SettingsFocus::AuditFilter;
                    cx.notify();
                })),
        ),
    );

    let filtered_audit: Vec<_> = settings
        .audit_log
        .iter()
        .filter(|entry| {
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
        audit_card = audit_card.child(row_divider(tokens)).child(
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No matching audit entries."),
        );
    } else {
        for entry in filtered_audit {
            let (dec_label, dec_color) = match entry.decision {
                PermissionDecision::AllowOnce => ("Allow Once", tokens.success),
                PermissionDecision::AllowSession => ("Allow Session", tokens.success),
                PermissionDecision::Deny => ("Deny", tokens.danger),
            };
            audit_card =
                audit_card.child(row_divider(tokens)).child(
                    div()
                        .px_4()
                        .py_2p5()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(format!(
                                            "{} · {}",
                                            sanitize_single_line(&entry.backend),
                                            sanitize_single_line(&entry.tool_name)
                                        )),
                                )
                                .child(div().text_color(ThemeTokens::color(dec_color)).child(
                                    format!(
                                        "{dec_label} ({})",
                                        sanitize_single_line(&entry.decided_by)
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .truncate()
                                .child(format!(
                                    "rule: {} · args: {}",
                                    sanitize_single_line(&entry.rule_matched),
                                    sanitize_single_line(&entry.args_json)
                                )),
                        ),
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
        .child(group_label("Policy & sandbox", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    "Default autonomy mode",
                    Some("Controls whether agents ask before editing files or running commands."),
                    mode_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "OS sandbox mode",
                    Some("Process-level filesystem isolation for agent commands."),
                    sandbox_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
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
                .child(
                    div()
                        .px_4()
                        .py_2p5()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(format!(
                            "Allowlist: {} rule(s) · Denylist: {} rule(s) · Protected globs: {} (edit lists in Raw config.toml)",
                            cfg.permissions.shell_allowlist.len(),
                            cfg.permissions.shell_denylist.len(),
                            cfg.permissions.extra_protected_globs.len()
                        )),
                ),
        )
        .child(
            div()
                .px_1()
                .pt_2()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_muted))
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
