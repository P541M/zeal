//! Privacy settings section: grounded summary of local data storage and honest
//! placeholders for upcoming screen-sharing and notification privacy controls.

use super::{
    disabled_setting_row, group_label, grouped_card, option_pill, row_divider, section_heading,
    setting_row, status_badge,
};
use crate::settings_model::SettingsSection;
use crate::theme::{ThemeTokens, font_size};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px};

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

fn storage_tag(label: &str, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .font_family(MONO_FONT)
        .text_size(px(font_size::TRIGGER))
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(label.to_string())
}

pub(super) fn render_privacy_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let local_data_card = grouped_card(tokens)
        .child(setting_row(
            app,
            "API keys & tokens",
            Some("Stored in your OS keychain or read from environment variables. Never written to config.toml or logs."),
            status_badge(
                "OS keychain",
                tokens.status_ready_text,
                tokens.status_ready_bg,
            ),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Local data storage",
            Some("Sessions, events, memories, and the permission audit log live in Zeal's local SQLite database."),
            storage_tag("SQLite", tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Shadow Git checkpoints",
            Some("Turn snapshots are stored in a local shadow Git store outside your repository's commit history."),
            storage_tag("Local Git", tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Workspace browser profiles",
            Some("Cookies, local storage, and signed-in sessions are isolated per workspace."),
            option_pill(("privacy-open-history", 0), "Manage", false, tokens).on_click(
                cx.listener(|app, _ev, _w, cx| {
                    app.select_settings_section(SettingsSection::History, cx);
                }),
            ),
            tokens,
        ));

    let screen_card = grouped_card(tokens)
        .child(disabled_setting_row(
            app,
            "Privacy mode",
            Some("Hide emails and local file paths while sharing your screen."),
            "Not yet available — tracked in #205.",
            static_toggle_preview(tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(disabled_setting_row(
            app,
            "Notification previews",
            Some("Use generic alert text instead of prompt or tool details in desktop notifications."),
            "Not yet available — tracked in #205.",
            static_toggle_preview(tokens),
            tokens,
        ));

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Privacy",
            "How Zeal handles local data, credentials, and screen sharing.",
            tokens,
        ))
        .child(group_label("Local data handling", tokens))
        .child(local_data_card)
        .child(group_label("Screen sharing & notifications", tokens))
        .child(screen_card)
}
