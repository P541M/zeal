//! Files & Diffs: viewer and Review display preferences (`[files]`), with a
//! preview drawn the way they apply.

use super::{
    group_label, grouped_card, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, toggle_switch,
};
use crate::actions::reveal_with_tabs;
use crate::settings_model::SettingsSection;
use crate::syntax::{SyntaxLang, highlight_code_line};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Styled, StyledText, div, prelude::*, px,
};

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
        text: "\traw.trim().to_string()",
    },
    PreviewLine {
        old: None,
        new: Some(43),
        kind: PreviewLineKind::Add,
        text: "\tlet cleaned = raw.trim();",
    },
    PreviewLine {
        old: None,
        new: Some(44),
        kind: PreviewLineKind::Add,
        text: "\tif cleaned.is_empty() { \"Untitled\".into() } else { cleaned.to_string() } // never blank",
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
    let view = &app.state.settings.parsed_config.files;
    let wrap = view.word_wrap;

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
        let text = reveal_with_tabs(line.text, view.tab_width);
        let highlights = highlight_code_line(&text, SyntaxLang::Rust, app.state.theme_mode);
        body = body.child(
            div()
                .w_full()
                .map(|el| {
                    if wrap {
                        el.min_h(px(row_height))
                            .line_height(px(row_height))
                            .items_start()
                    } else {
                        el.h(px(row_height)).items_center()
                    }
                })
                .px(px(10.0))
                .when_some(bg, |el, tint| el.bg(ThemeTokens::color(tint)))
                .flex()
                .gap_2()
                .font_family(mono_family)
                .text_size(px(mono_px))
                .when(view.line_numbers, |el| {
                    el.child(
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
                })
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
                        .when(!wrap, |el| el.whitespace_nowrap().overflow_hidden())
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(StyledText::new(text).with_highlights(highlights)),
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

    let files = app.state.settings.parsed_config.files.clone();
    let toggle = |key: &'static str, value: bool, cx: &mut Context<ZealGuiApp>| {
        toggle_switch((key, 0), value, tokens).on_click(cx.listener(move |app, _ev, _w, cx| {
            let next = if value { "false" } else { "true" };
            app.set_config_value("files", key, next, cx);
        }))
    };
    let mut tab_widths = segmented_group(tokens);
    for width in [2_u8, 4, 8] {
        tab_widths = tab_widths.child(
            segment_pill(
                ("files-tab-width", usize::from(width)),
                &width.to_string(),
                files.tab_width == width,
                tokens,
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.set_config_value("files", "tab_width", &width.to_string(), cx);
            })),
        );
    }
    let defaults_card = grouped_card(tokens)
        .child(setting_row(
            app,
            "Line numbers",
            Some("In the Files viewer and in Review diffs."),
            toggle("line_numbers", files.line_numbers, cx),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Word wrap",
            Some("Wrap long lines instead of scrolling sideways. The Files viewer can override this for one tab."),
            toggle("word_wrap", files.word_wrap, cx),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Tab width",
            Some("Columns between tab stops. Files are not changed."),
            tab_widths,
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Open changed files",
            Some("Review shows diffs when it first lists files, for up to 10 of them. Open files share 1000 diff lines."),
            toggle("expand_diffs", files.expand_diffs, cx),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Defaults",
            Some("Line numbers on, wrap off, tab width 4, files closed."),
            option_pill(("files-reset", 0), "Reset", false, tokens).on_click(cx.listener(
                |app, _ev, _w, cx| {
                    if let Some(cmd) = app.state.settings.build_reset_files_command()
                        && !app.send(cmd)
                    {
                        app.state.settings.saving_config = false;
                    }
                    cx.notify();
                },
            )),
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
        .child(group_label("Viewer & Review", tokens))
        .child(defaults_card)
        .child(group_label("Typography", tokens))
        .child(typography_card)
}
