//! Terminal: active monospace font summary and honest read-only placeholders
//! for upcoming shell, cursor, and scrollback preferences.

use super::{
    disabled_setting_row, group_label, grouped_card, option_pill, row_divider, section_heading,
    setting_row,
};
use crate::settings_model::SettingsSection;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};

const UNAVAILABLE_NOTE: &str = "Uses platform defaults — configurable options tracked in #203.";

fn static_segmented(options: &[(&str, bool)], tokens: &ThemeTokens) -> gpui::Div {
    let mut group = div()
        .p(px(2.0))
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .items_center()
        .gap(px(2.0));
    for &(label, active) in options {
        group = group.child(
            div()
                .whitespace_nowrap()
                .px_2()
                .py(px(3.0))
                .rounded(px(radius::TRIGGER))
                .text_size(px(font_size::TRIGGER))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .when(active, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .text_color(ThemeTokens::color(if active {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .child(label.to_string()),
        );
    }
    group
}

fn static_value_pill(label: &str, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .whitespace_nowrap()
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .text_size(px(font_size::TRIGGER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(tokens.text_primary))
        .child(label.to_string())
}

pub(super) fn render_terminal_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let appearance = &app.state.appearance;
    let font_name = appearance.mono_font.display_name();
    let font_px = appearance.mono_px();
    let font_family = appearance.mono_font_family();
    let font_summary = format!("{font_name} · {} px", appearance.mono_font_size);

    let font_card = grouped_card(tokens)
        .child(setting_row(
            app,
            font_name,
            Some(&format!(
                "Active monospace font ({font_summary}). Change it in Appearance."
            )),
            option_pill(
                ("terminal-open-appearance", 0),
                "Open Appearance",
                false,
                tokens,
            )
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.select_settings_section(SettingsSection::Appearance, cx);
            })),
            tokens,
        ))
        .child(
            div()
                .w_full()
                .min_w_0()
                .mt(px(2.0))
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.surface_canvas))
                .font_family(font_family)
                .text_size(px(font_px))
                .text_color(ThemeTokens::color(tokens.terminal_fg))
                .overflow_hidden()
                .whitespace_nowrap()
                .child("$ cargo test --workspace"),
        );

    let behavior_card = grouped_card(tokens)
        .child(disabled_setting_row(
            app,
            "Default shell",
            Some("Program launched when opening a new embedded terminal tab."),
            UNAVAILABLE_NOTE,
            static_value_pill("System default", tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(disabled_setting_row(
            app,
            "Cursor style",
            Some("Shape of the cursor inside the embedded terminal."),
            UNAVAILABLE_NOTE,
            static_segmented(&[("Block", true), ("Bar", false), ("Line", false)], tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(disabled_setting_row(
            app,
            "Scrollback limit",
            Some("Maximum number of output lines retained per terminal session."),
            UNAVAILABLE_NOTE,
            static_value_pill("Default", tokens),
            tokens,
        ));

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading(
            "Terminal",
            "Shell, appearance, and scrollback defaults for the embedded terminal.",
            tokens,
        ))
        .child(group_label("Current terminal font", tokens))
        .child(font_card)
        .child(group_label("Shell & behavior", tokens))
        .child(behavior_card)
}
