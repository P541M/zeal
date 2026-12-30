//! History & Site Data settings section: workspace browser profile management
//! and honest placeholders for local browsing history.

use super::{
    danger_pill, disabled_setting_row, empty_card_row, group_label, grouped_card, row_divider,
    section_heading, setting_row,
};
use crate::actions::sanitize_single_line;
use crate::icons::Icon;
use crate::settings_model::format_bytes;
use crate::theme::{ThemeTokens, font_size};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use std::path::Path;

fn static_toggle_preview(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .flex_shrink_0()
        .w(px(40.0))
        .h(px(23.0))
        .p(px(2.5))
        .rounded_full()
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .items_center()
        .justify_start()
        .child(
            div()
                .size(px(18.0))
                .rounded_full()
                .bg(ThemeTokens::color(tokens.text_muted)),
        )
}

fn elide_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    let head = max_chars / 3;
    let tail = max_chars - head - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

pub(super) fn render_history_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let workspace = app.state.workspace_root.as_str();

    let profile_card = if workspace.is_empty() {
        grouped_card(tokens).child(empty_card_row(
            Icon::Globe,
            "No workspace open",
            Some("Open a workspace to inspect or clear its browser profile."),
            tokens,
        ))
    } else {
        let workspace_name = Path::new(workspace)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(sanitize_single_line)
            .unwrap_or_else(|| sanitize_single_line(workspace));
        let workspace_name = app.state.shown_project(workspace, &workspace_name);
        let workspace_path = app.state.shown_name(&sanitize_single_line(workspace));

        let size_label = match &settings.browser_info {
            None => "Loading…".to_string(),
            Some((_, None)) => "No profile data stored yet".to_string(),
            Some((_, Some(bytes))) => format_bytes(*bytes),
        };
        let armed = settings.clear_profile_armed(workspace);
        let clear_label = if armed {
            "Confirm delete"
        } else {
            "Clear profile"
        };
        let clear_desc = if armed {
            "Click again to permanently delete cookies, local storage, and signed-in sessions for this workspace."
        } else {
            "Removes cookies, local storage, and signed-in sessions for this workspace."
        };
        let clear_btn = danger_pill(("br-clear", 0), clear_label, tokens)
            .when(armed, |btn| {
                btn.bg(ThemeTokens::color(tokens.danger))
                    .text_color(ThemeTokens::color(0xF6F7F9FF))
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .on_click(cx.listener(|app, _ev, _w, cx| app.click_clear_profile(cx)));

        grouped_card(tokens)
            .child(
                super::search_row(app, "Workspace browser profile", tokens)
                    .w_full()
                    .px(px(11.0))
                    .min_h(px(50.0))
                    .py(px(if app.state.appearance.density.is_compact() {
                        6.0
                    } else {
                        10.0
                    }))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_size(px(font_size::BASE))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child("Workspace browser profile"),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(MONO_FONT)
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(size_label),
                            ),
                    )
                    .child(
                        div()
                            .id(("history-ws-path", 0usize))
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(MONO_FONT)
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(elide_middle(
                                &format!("{workspace_name} · {workspace_path}"),
                                72,
                            ))
                            .tooltip(crate::views::text_tooltip(workspace_path, tokens)),
                    ),
            )
            .child(row_divider(tokens))
            .child(setting_row(
                app,
                "Clear browser profile",
                Some(clear_desc),
                clear_btn,
                tokens,
            ))
    };

    let history_card = grouped_card(tokens)
        .child(disabled_setting_row(
            app,
            "Save local browsing history",
            Some("Record visited URLs locally for quick recall in the Browser tab."),
            "Not yet available — tracked in #199.",
            static_toggle_preview(tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(disabled_setting_row(
            app,
            "Retention",
            Some("Automatically expire older local browsing history entries."),
            "Not yet available — tracked in #199.",
            div()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Unavailable"),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(empty_card_row(
            Icon::Clock,
            "No browsing history recorded yet",
            Some("Zeal does not maintain a local browsing history log yet."),
            tokens,
        ));

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "History & Site Data",
            "Workspace-scoped browser profile data and local browsing history.",
            tokens,
        ))
        .child(group_label("Workspace browser profile", tokens))
        .child(profile_card)
        .child(
            super::search_row(app, "Browsing history", tokens)
                .child(group_label("Browsing history", tokens)),
        )
        .child(history_card)
}
