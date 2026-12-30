use super::{
    danger_pill, disclosure_row, empty_card_row, group_label, grouped_card, inline_search_bar,
    option_pill, row_divider, section_heading,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::SettingsFocus;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{ConnectionHealth, ConnectionSourceKind};

pub(super) fn render_plugins_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let linked = app.state.connections.settings_linked_entries();
    let query = settings.plugins_search.trim().to_lowercase();

    let has_linked = !linked.is_empty();
    let header = div()
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_3()
        .child(div().flex_1().min_w(px(200.0)).child(section_heading(
            "Plugins",
            "Linked plugins and global MCP servers. Open the hub to discover or connect more.",
            tokens,
        )))
        .when(has_linked, |row| {
            row.child(
                div().flex_shrink_0().pt_1().child(
                    option_pill(
                        ("settings-plugins-browse-btn", 0),
                        "Open Hub",
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.open_connections_hub(crate::connections::HubOrigin::Settings, cx);
                    })),
                ),
            )
        });

    let search_bar = inline_search_bar(
        app,
        "plugins-search-input",
        &settings.plugins_search,
        "Filter linked plugins by name, source, scope, or capability…",
        SettingsFocus::PluginsSearch,
        tokens,
        cx,
    );

    let mut card = grouped_card(tokens);
    if linked.is_empty() {
        card = card.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .pb_4()
                .child(empty_card_row(
                    Icon::Puzzle,
                    "No plugins connected",
                    Some("Browse the Plugins & Connections hub to discover and link extensions."),
                    tokens,
                ))
                .child(
                    div()
                        .id("settings-plugins-browse-empty")
                        .cursor_pointer()
                        .px_3()
                        .py_1p5()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(tokens.accent))
                        .hover(|s| s.opacity(0.92))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.bg_canvas))
                        .child(lucide_icon(Icon::Puzzle, 13.0, tokens.bg_canvas))
                        .child("Browse plugins")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.open_connections_hub(crate::connections::HubOrigin::Settings, cx);
                        })),
                ),
        );
    } else {
        let filtered: Vec<_> = linked
            .into_iter()
            .enumerate()
            .filter(|(_, entry)| {
                if query.is_empty() {
                    return true;
                }
                let src = crate::views::connections::source_label(entry.source).to_lowercase();
                let scope = crate::views::connections::scope_label(entry.scope).to_lowercase();
                entry.name.to_lowercase().contains(&query)
                    || src.contains(&query)
                    || scope.contains(&query)
                    || entry
                        .purpose
                        .as_deref()
                        .is_some_and(|p| p.to_lowercase().contains(&query))
                    || entry
                        .target
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(&query))
                    || entry
                        .tools
                        .iter()
                        .any(|tool| tool.to_lowercase().contains(&query))
            })
            .collect();

        if filtered.is_empty() {
            card = card.child(empty_card_row(
                Icon::Search,
                "No matching plugins",
                Some("Try filtering by a different name, source, scope, or tool."),
                tokens,
            ));
        } else {
            for (pos, (idx, entry)) in filtered.into_iter().enumerate() {
                if pos > 0 {
                    card = card.child(row_divider(tokens));
                }
                let key = entry.key.clone();
                let is_global_mcp = entry.source == ConnectionSourceKind::GlobalMcp;
                let row_icon = if is_global_mcp {
                    Icon::Plug
                } else {
                    Icon::Puzzle
                };
                let src_label = crate::views::connections::source_label(entry.source);
                let scope_label = crate::views::connections::scope_label(entry.scope);
                let meta = if entry.tools_discovered || !entry.tools.is_empty() {
                    format!(
                        "{src_label} · {scope_label} · {} tool(s)",
                        entry.tools.len()
                    )
                } else {
                    format!("{src_label} · {scope_label}")
                };
                let detail_key = format!("plugin:{:?}:{}", entry.key.source, entry.key.id);
                let is_expanded = settings.is_detail_expanded(&detail_key);
                let detail_key_click = detail_key.clone();
                let purpose = entry
                    .purpose
                    .as_deref()
                    .map(|text| app.state.shown(&sanitize_single_line(text)));
                let target = entry
                    .target
                    .as_deref()
                    .map(|text| app.state.shown(&sanitize_single_line(text)));
                let detail = entry
                    .detail
                    .as_deref()
                    .map(|text| app.state.shown(&sanitize_single_line(text)));
                let is_error = matches!(
                    entry.health,
                    ConnectionHealth::Failed
                        | ConnectionHealth::Invalid
                        | ConnectionHealth::Restricted
                );
                let tools_preview = (!entry.tools.is_empty()).then(|| {
                    entry
                        .tools
                        .iter()
                        .map(|t| sanitize_single_line(t))
                        .collect::<Vec<_>>()
                        .join(", ")
                });
                let mentions_preview = (!entry.mentions.is_empty()).then(|| {
                    entry
                        .mentions
                        .iter()
                        .map(|m| sanitize_single_line(m))
                        .collect::<Vec<_>>()
                        .join(", ")
                });
                let req_names = (!entry.requirements.is_empty()).then(|| {
                    entry
                        .requirements
                        .iter()
                        .map(|r| sanitize_single_line(&r.name))
                        .collect::<Vec<_>>()
                        .join(", ")
                });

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
                                                row_icon,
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
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .text_size(px(font_size::BASE))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(ThemeTokens::color(
                                                                    tokens.text_primary,
                                                                ))
                                                                .child(sanitize_single_line(
                                                                    &entry.name,
                                                                )),
                                                        )
                                                        .child(
                                                            crate::views::connections::health_badge(
                                                                entry.health,
                                                                tokens,
                                                            ),
                                                        ),
                                                )
                                                .when_some(purpose, |col, text| {
                                                    col.child(
                                                        div()
                                                            .text_size(px(font_size::TRIGGER))
                                                            .text_color(ThemeTokens::color(
                                                                tokens.text_secondary,
                                                            ))
                                                            .truncate()
                                                            .child(text),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(ThemeTokens::color(
                                                            tokens.text_secondary,
                                                        ))
                                                        .child(meta),
                                                )
                                                .when(is_error, |col| {
                                                    if let Some(ref err) = detail {
                                                        col.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(ThemeTokens::color(
                                                                    if matches!(
                                                                        entry.health,
                                                                        ConnectionHealth::Failed
                                                                            | ConnectionHealth::Invalid
                                                                    ) {
                                                                        tokens.danger
                                                                    } else {
                                                                        tokens.warning
                                                                    },
                                                                ))
                                                                .child(err.clone()),
                                                        )
                                                    } else {
                                                        col
                                                    }
                                                }),
                                        ),
                                )
                                .child(
                                    danger_pill(
                                        ("settings-plugin-disconnect", idx),
                                        "Disconnect",
                                        tokens,
                                    )
                                    .on_click(cx.listener(
                                        move |app, _ev, _w, cx| {
                                            let confirmation = if is_global_mcp {
                                                crate::connections::HubConfirmation::RemoveGlobalServer {
                                                    key: key.clone(),
                                                }
                                            } else {
                                                crate::connections::HubConfirmation::DisconnectPlugin {
                                                    key: key.clone(),
                                                }
                                            };
                                            app.open_connections_confirmation(
                                                crate::connections::HubOrigin::Settings,
                                                key.clone(),
                                                confirmation,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        )
                        .child(
                            disclosure_row(
                                ("plugin-detail-toggle", idx),
                                "Details & capabilities",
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
                                    .when_some(target, |box_el, t| {
                                        box_el.child(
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
                                                        .child(t),
                                                ),
                                        )
                                    })
                                    .when_some(tools_preview, |box_el, tools| {
                                        box_el.child(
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
                                                        .child("Discovered tools"),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_family(MONO_FONT)
                                                        .text_color(ThemeTokens::color(
                                                            tokens.text_primary,
                                                        ))
                                                        .child(tools),
                                                ),
                                        )
                                    })
                                    .when_some(mentions_preview, |box_el, mentions| {
                                        box_el.child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child(format!("Mentions: {mentions}")),
                                        )
                                    })
                                    .when_some(req_names, |box_el, reqs| {
                                        box_el.child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child(format!("Required variables: {reqs}")),
                                        )
                                    })
                                    .when_some(detail.filter(|_| !is_error), |box_el, d| {
                                        box_el.child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child(d),
                                        )
                                    }),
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
        .child(group_label("Linked connections", tokens))
        .child(card)
}
