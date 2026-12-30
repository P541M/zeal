//! Files & Diffs: live diff preview using the active font and theme tokens,
//! plus honest read-only placeholders for upcoming viewer and diff defaults.

use super::{
    disabled_setting_row, group_label, grouped_card, option_pill, row_divider, section_heading,
    setting_row,
};
use crate::settings_model::SettingsSection;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};

const UNAVAILABLE_NOTE: &str = "Not yet configurable — tracked in #202.";

#[derive(Clone, Copy)]
enum PreviewLineKind {
    Context,
    Remove,
    Add,
}

struct PreviewLine {
    old: Option<u16>,
    new: Option<u16>,
    kind: PreviewLineKind,
    text: &'static str,
}

const SAMPLE_DIFF: &[PreviewLine] = &[
    PreviewLine {
        old: Some(42),
        new: Some(42),
        kind: PreviewLineKind::Context,
        text: "pub fn format_title(raw: &str) -> String {",
    },
    PreviewLine {
        old: Some(43),
        new: None,
        kind: PreviewLineKind::Remove,
        text: "    raw.trim().to_string()",
    },
    PreviewLine {
        old: None,
        new: Some(43),
        kind: PreviewLineKind::Add,
        text: "    let cleaned = raw.trim();",
    },
    PreviewLine {
        old: None,
        new: Some(44),
        kind: PreviewLineKind::Add,
        text: "    if s.is_empty() { \"Untitled\".into() } else { s.into() }",
    },
    PreviewLine {
        old: Some(44),
        new: Some(45),
        kind: PreviewLineKind::Context,
        text: "}",
    },
];

fn diff_tint(color: u32) -> u32 {
    (color & 0xFFFF_FF00) | 0x1F
}

fn static_toggle(checked: bool, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w(px(40.0))
        .h(px(23.0))
        .p(px(2.5))
        .rounded_full()
        .bg(ThemeTokens::color(if checked {
            tokens.accent
        } else {
            tokens.surface_subtle
        }))
        .flex()
        .items_center()
        .when(checked, |el| el.justify_end())
        .when(!checked, |el| el.justify_start())
        .child(
            div()
                .size(px(18.0))
                .rounded_full()
                .bg(ThemeTokens::color(if checked {
                    0xF6F7F9FF
                } else {
                    tokens.text_secondary
                })),
        )
}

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

fn format_line_no(num: Option<u16>) -> String {
    match num {
        Some(n) => format!("{n:>3}"),
        None => "   ".to_string(),
    }
}

fn diff_preview_card(app: &ZealGuiApp, tokens: &ThemeTokens) -> gpui::Div {
    let appearance = &app.state.appearance;
    let mono_family = appearance.mono_font_family();
    let mono_px = appearance.mono_px();
    let row_height = appearance.mono_row_height_px();

    let header = div()
        .w_full()
        .px(px(12.0))
        .py(px(8.0))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(mono_family)
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("crates/zeal-gui/src/titles.rs"),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .font_family(mono_family)
                .text_size(px(font_size::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .child(
                    div()
                        .text_color(ThemeTokens::color(tokens.success))
                        .child("+2"),
                )
                .child(
                    div()
                        .text_color(ThemeTokens::color(tokens.danger))
                        .child("−1"),
                ),
        );

    let mut body = div()
        .w_full()
        .mt(px(2.0))
        .overflow_hidden()
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_canvas))
        .py(px(4.0))
        .flex()
        .flex_col();

    for line in SAMPLE_DIFF {
        let (sign, sign_color, bg) = match line.kind {
            PreviewLineKind::Add => ("+", tokens.success, Some(diff_tint(tokens.success))),
            PreviewLineKind::Remove => ("−", tokens.danger, Some(diff_tint(tokens.danger))),
            PreviewLineKind::Context => (" ", tokens.text_muted, None),
        };
        body = body.child(
            div()
                .w_full()
                .h(px(row_height))
                .px(px(10.0))
                .when_some(bg, |el, tint| el.bg(ThemeTokens::color(tint)))
                .flex()
                .items_center()
                .gap_2()
                .font_family(mono_family)
                .text_size(px(mono_px))
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(
                            div()
                                .w(px(26.0))
                                .text_right()
                                .child(format_line_no(line.old)),
                        )
                        .child(
                            div()
                                .w(px(26.0))
                                .text_right()
                                .child(format_line_no(line.new)),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(12.0))
                        .text_color(ThemeTokens::color(sign_color))
                        .child(sign),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(line.text),
                ),
        );
    }

    grouped_card(tokens).child(header).child(body)
}

pub(super) fn render_files_diffs_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let appearance = &app.state.appearance;
    let font_summary = format!(
        "{} · {} px",
        appearance.mono_font.display_name(),
        appearance.mono_font_size
    );

    let defaults_card = grouped_card(tokens)
        .child(disabled_setting_row(
            app,
            "Line numbers",
            Some("Show old and new line numbers in file views and diff gutters."),
            UNAVAILABLE_NOTE,
            static_toggle(true, tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(disabled_setting_row(
            app,
            "Word wrap",
            Some("Wrap long lines inside file previews and diffs."),
            UNAVAILABLE_NOTE,
            static_toggle(false, tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(disabled_setting_row(
            app,
            "Diff layout",
            Some("Choose how changed lines are arranged in Review."),
            UNAVAILABLE_NOTE,
            static_segmented(&[("Unified", true), ("Split", false)], tokens),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(disabled_setting_row(
            app,
            "Tab width",
            Some("Number of spaces rendered for each tab character."),
            UNAVAILABLE_NOTE,
            static_value_pill("4 spaces", tokens),
            tokens,
        ));

    let typography_card = grouped_card(tokens).child(setting_row(
        app,
        "Code & diff font",
        Some(&format!("Currently using {font_summary}.")),
        option_pill(
            ("files-open-appearance", 0),
            "Open Appearance",
            false,
            tokens,
        )
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.select_settings_section(SettingsSection::Appearance, cx);
        })),
        tokens,
    ));

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading(
            "Files & Diffs",
            "File viewer and diff display preferences.",
            tokens,
        ))
        .child(group_label("Diff preview", tokens))
        .child(diff_preview_card(app, tokens))
        .child(group_label("Viewer & diff defaults", tokens))
        .child(defaults_card)
        .child(group_label("Typography", tokens))
        .child(typography_card)
}
