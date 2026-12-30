use super::{
    disclosure_row, empty_card_row, group_label, grouped_card, inline_search_bar, option_pill,
    row_divider, section_heading, status_badge,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::SettingsFocus;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{ClientCommand, ExtensionScope, McpServerState};

pub(super) fn render_mcp_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let servers = &settings.mcp_servers;
    let has_session = app.state.active_session_id.is_some();
    let query = settings.mcp_search.trim().to_lowercase();

    let header = div()
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_3()
        .child(div().flex_1().min_w(px(200.0)).child(section_heading(
            "MCP Servers",
            "Inspect live server status, discovered tools, and restart servers.",
            tokens,
        )))
        .child(div().flex_shrink_0().pt_1().child(
            option_pill(("mcp-edit-config", 0), "Edit in config.toml", false, tokens).on_click(
                cx.listener(|app, _ev, _w, cx| {
                    app.open_settings_raw();
                    cx.notify();
                }),
            ),
        ));

    let search_bar = inline_search_bar(
        app,
        "mcp-search-input",
        &settings.mcp_search,
        "Filter servers by name, target, scope, or tool…",
        SettingsFocus::McpSearch,
        tokens,
        cx,
    );

    let mut card = grouped_card(tokens);
    if servers.is_empty() {
        card = card.child(empty_card_row(
            Icon::Plug,
            "No MCP servers configured",
            Some("Add servers in config.toml or connect one through Plugins & Connections."),
            tokens,
        ));
    } else {
        let filtered: Vec<_> = servers
            .iter()
            .enumerate()
            .filter(|(_, srv)| {
                if query.is_empty() {
                    return true;
                }
                let scope_label = match srv.scope {
                    ExtensionScope::Global => "global",
                    ExtensionScope::Plugin => "plugin",
                    ExtensionScope::Project => "project",
                };
                srv.name.to_lowercase().contains(&query)
                    || srv.target.to_lowercase().contains(&query)
                    || scope_label.contains(&query)
                    || srv
                        .tools
                        .iter()
                        .any(|tool| tool.to_lowercase().contains(&query))
            })
            .collect();

        if filtered.is_empty() {
            card = card.child(empty_card_row(
                Icon::Search,
                "No matching MCP servers",
                Some("Try filtering by a different server name, target, or tool."),
                tokens,
            ));
        } else {
            for (pos, (idx, srv)) in filtered.into_iter().enumerate() {
                if pos > 0 {
                    card = card.child(row_divider(tokens));
                }
                let (st_label, st_dot, st_fg, st_bg) = match srv.state {
                    McpServerState::Ready => (
                        "Ready",
                        tokens.success,
                        tokens.status_ready_text,
                        tokens.status_ready_bg,
                    ),
                    McpServerState::Starting => (
                        "Starting",
                        tokens.accent,
                        tokens.accent_text,
                        tokens.accent_soft,
                    ),
                    McpServerState::Stopped => (
                        "Stopped",
                        tokens.text_muted,
                        tokens.text_secondary,
                        tokens.surface_subtle,
                    ),
                    McpServerState::Disabled => (
                        "Disabled",
                        tokens.text_muted,
                        tokens.text_secondary,
                        tokens.surface_subtle,
                    ),
                    McpServerState::Untrusted => (
                        "Untrusted",
                        tokens.warning,
                        tokens.warning,
                        tokens.status_warning_bg,
                    ),
                    McpServerState::Failed => (
                        "Failed",
                        tokens.danger,
                        tokens.danger,
                        tokens.status_danger_bg,
                    ),
                };
                let scope_label = match srv.scope {
                    ExtensionScope::Global => "Global",
                    ExtensionScope::Plugin => "Plugin",
                    ExtensionScope::Project => "Project",
                };
                let detail_key = format!("mcp:{idx}:{scope_label}:{}", srv.name);
                let is_expanded = settings.is_detail_expanded(&detail_key);
                let detail_key_click = detail_key.clone();
                let srv_name = srv.name.clone();
                let sanitized_target = app.state.shown(&sanitize_single_line(&srv.target));
                let sanitized_detail = srv
                    .detail
                    .as_deref()
                    .map(|detail| app.state.shown(&sanitize_single_line(detail)));
                let tool_count_text = format!("{} tool(s)", srv.tools.len());

                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(radius::ROW))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(200.0))
                                        .flex()
                                        .items_start()
                                        .gap_2p5()
                                        .child(
                                            div().pt(px(2.0)).flex_shrink_0().child(lucide_icon(
                                                Icon::Plug,
                                                14.0,
                                                tokens.text_secondary,
                                            )),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_wrap()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .size(px(6.0))
                                                                .rounded_full()
                                                                .bg(ThemeTokens::color(st_dot)),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(font_size::BASE))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(ThemeTokens::color(
                                                                    tokens.text_primary,
                                                                ))
                                                                .child(sanitize_single_line(
                                                                    &srv.name,
                                                                )),
                                                        )
                                                        .child(status_badge(
                                                            scope_label,
                                                            tokens.text_secondary,
                                                            tokens.surface_subtle,
                                                        ))
                                                        .child(status_badge(
                                                            st_label, st_fg, st_bg,
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(ThemeTokens::color(
                                                            tokens.text_secondary,
                                                        ))
                                                        .truncate()
                                                        .child(format!(
                                                            "{sanitized_target} · {tool_count_text}"
                                                        )),
                                                )
                                                .when(
                                                    srv.state == McpServerState::Failed,
                                                    |col| {
                                                        if let Some(ref err) = sanitized_detail {
                                                            col.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(ThemeTokens::color(
                                                                        tokens.danger,
                                                                    ))
                                                                    .child(err.clone()),
                                                            )
                                                        } else {
                                                            col
                                                        }
                                                    },
                                                ),
                                        ),
                                )
                                .when(has_session, |row| {
                                    row.child(
                                        option_pill(("mcp-restart", idx), "Restart", false, tokens)
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                if let Some(sid) =
                                                    app.state.active_session_id.clone()
                                                {
                                                    app.send(ClientCommand::RestartMcpServer {
                                                        session_id: sid,
                                                        server: srv_name.clone(),
                                                    });
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                }),
                        )
                        .child(
                            disclosure_row(
                                ("mcp-detail-toggle", idx),
                                "Server details & tools",
                                None,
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
                            let tools_text = if srv.tools.is_empty() {
                                "No tools discovered yet.".to_string()
                            } else {
                                srv.tools
                                    .iter()
                                    .map(|t| sanitize_single_line(t))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            };
                            let vars_text = (!srv.variables.is_empty()).then(|| {
                                srv.variables
                                    .iter()
                                    .map(|v| sanitize_single_line(v))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            });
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
                                    .when(srv.state == McpServerState::Untrusted, |box_el| {
                                        box_el.child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(tokens.warning))
                                                .child(
                                                    "Project MCP servers stay inert until hash-pinned workspace trust is granted.",
                                                ),
                                        )
                                    })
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
                                                    .child("Target"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family(MONO_FONT)
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_primary,
                                                    ))
                                                    .child(sanitized_target),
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
                                                    .child(format!("Tools ({})", srv.tools.len())),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family(MONO_FONT)
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_primary,
                                                    ))
                                                    .child(tools_text),
                                            ),
                                    )
                                    .when_some(vars_text, |box_el, vars| {
                                        box_el.child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child(format!("Environment variables: {vars}")),
                                        )
                                    })
                                    .when_some(
                                        sanitized_detail
                                            .filter(|_| srv.state != McpServerState::Failed),
                                        |box_el, d| {
                                            box_el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child(d),
                                            )
                                        },
                                    ),
                            )
                        }),
                );
            }
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(header)
        .child(search_bar)
        .child(group_label("Configured servers", tokens))
        .child(card)
}
