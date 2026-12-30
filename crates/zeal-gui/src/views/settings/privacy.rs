//! Privacy settings section: local data storage, privacy mode, and notification text.

use super::{
    group_label, grouped_card, option_pill, row_divider, section_heading, setting_row,
    status_badge, toggle_switch,
};
use crate::privacy::mask_text;
use crate::settings_model::SettingsSection;
use crate::theme::{ThemeTokens, font_size};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px};

/// Synthetic values, shown through the same masking that the app uses.
fn mask_preview(on: bool, tokens: &ThemeTokens) -> gpui::Div {
    let line = |label: &'static str, sample: &'static str, masked: String| {
        let value = if on { masked } else { sample.to_string() };
        div()
            .flex()
            .gap_2()
            .text_size(px(font_size::TRIGGER))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(96.0))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(MONO_FONT)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(value),
            )
    };
    let email = "sam@example.com";
    let folder = r"C:\Users\sam\code\atlas";
    div()
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(if on {
                    "Example, as drawn now"
                } else {
                    "Example, with privacy mode off"
                }),
        )
        .child(line("Account", email, mask_text(email)))
        .child(line("Folder", folder, mask_text(folder)))
        .child(line("Project", "atlas", "Project 1".to_string()))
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

    let privacy = &app.state.settings.parsed_config.privacy;
    let (mode, generic) = (privacy.mode, privacy.generic_notifications);
    let toggle =
        |id: &'static str, key: &'static str, value: bool, cx: &mut Context<ZealGuiApp>| {
            toggle_switch((id, 0), value, tokens).on_click(cx.listener(move |app, _ev, _w, cx| {
                let next = if value { "false" } else { "true" };
                app.set_config_value("privacy", key, next, cx);
            }))
        };
    // Stretched by the column: a percentage width is measured wrongly around wrapped rows.
    let screen_card = grouped_card(tokens)
        .w_auto()
        .child(setting_row(
            app,
            "Privacy mode",
            Some("Desktop app: mask emails, folder paths, project names and GitHub accounts and repositories. Notifications become generic."),
            toggle("privacy-mode", "mode", mode, cx),
            tokens,
        ))
        .child(mask_preview(mode, tokens))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Generic notification text",
            Some(if mode {
                "On while privacy mode is on: notifications say only what happened, not prompts, tools or errors."
            } else {
                "Notifications say only what happened, without prompt, tool or error details."
            }),
            if mode {
                // Privacy mode forces it, so it shows on and does not react.
                toggle_switch(("privacy-generic-notifications", 0), true, tokens)
                    .opacity(0.5)
                    .cursor_default()
            } else {
                toggle(
                    "privacy-generic-notifications",
                    "generic_notifications",
                    generic,
                    cx,
                )
            },
            tokens,
        ));
    let limits = div()
        .px(px(2.0))
        .text_size(px(font_size::TRIGGER))
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(
            "Masking is not a guarantee. Chats, chat titles, terminal output, diffs, files, \
             branch names, pull request text, the browser, fields you are editing, system file \
             dialogs, the startup error window and the terminal client \
             stay readable. The window can still be captured, so check it before you share. \
             API keys are redacted whether these are on or off.",
        );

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
        .child(limits)
}
