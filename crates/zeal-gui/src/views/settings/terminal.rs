//! Terminal: live preview, trusted detected shell selection for new sessions,
//! and live font size, cursor style, and scrollback preferences.

use super::{
    PickerOption, group_label, grouped_card, icon_pill, option_pill, row_divider, section_heading,
    segment_pill, segmented_group, setting_row, settings_picker, stepper_pill,
};
use crate::actions::sanitize_single_line;
use crate::icons::Icon;
use crate::settings_model::{SettingsSection, step_value};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_core::TerminalCursorStyle;

const SCROLLBACK_PRESETS: [(&str, usize); 4] =
    [("500", 500), ("1k", 1_000), ("5k", 5_000), ("10k", 10_000)];

pub(super) fn render_terminal_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let term_cfg = &settings.parsed_config.terminal;
    let appearance = &app.state.appearance;

    let font_name = appearance.mono_font.display_name();
    let font_family = appearance.mono_font_family();
    let effective_font_size = term_cfg.font_size.unwrap_or(appearance.mono_font_size);
    let font_px = app.state.terminal_mono_px();
    let cursor_style = term_cfg.cursor_style;

    let preview_cursor = match cursor_style {
        TerminalCursorStyle::Block => div()
            .px(px(1.0))
            .bg(ThemeTokens::color(tokens.accent))
            .text_color(ThemeTokens::color(tokens.surface_chrome | 0xFF))
            .child(" "),
        TerminalCursorStyle::Bar => div().relative().child(" ").child(
            div()
                .absolute()
                .left_0()
                .top(px(1.0))
                .bottom(px(1.0))
                .w(px(2.0))
                .bg(ThemeTokens::color(tokens.accent)),
        ),
        TerminalCursorStyle::Underline => div().relative().child(" ").child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(2.0))
                .bg(ThemeTokens::color(tokens.accent)),
        ),
    };

    let preview_card = grouped_card(tokens)
        .child(setting_row(
            app,
            "Preview",
            Some(&format!(
                "{font_name} · {effective_font_size} px · Static preview (never spawns a shell)."
            )),
            option_pill(
                ("terminal-open-appearance", 0),
                "Font family",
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
                .flex()
                .items_center()
                .child("$ cargo check --workspace")
                .child(preview_cursor),
        );

    let default_label = settings
        .terminal_info
        .as_ref()
        .map(|(_, label)| label.as_str())
        .unwrap_or("System default");
    let unavailable_shell = settings.unavailable_configured_shell().map(str::to_string);
    let selected_shell_label = app
        .state
        .shown(&sanitize_single_line(&settings.selected_shell_label()));
    let shell_choices = settings.shell_choices();
    let trigger_tooltip = shell_choices
        .iter()
        .find(|choice| choice.selected)
        .and_then(|choice| {
            choice.path.as_deref().map(|path| {
                format!(
                    "{} — {}",
                    sanitize_single_line(&choice.label),
                    app.state.shown_name(&sanitize_single_line(path))
                )
            })
        })
        .or_else(|| {
            unavailable_shell.as_deref().map(|missing| {
                format!(
                    "Saved shell \"{}\" is unavailable",
                    app.state.shown(&sanitize_single_line(missing))
                )
            })
        });
    let shell_options = shell_choices
        .into_iter()
        .map(|choice| {
            let label = sanitize_single_line(&choice.label);
            let tooltip = choice.path.as_deref().map(|path| {
                let path = app.state.shown_name(&sanitize_single_line(path));
                format!("{label} — {path}")
            });
            PickerOption {
                value: choice.id,
                label,
                font: None,
                swatches: None,
                tooltip,
                selected: choice.selected,
            }
        })
        .collect();
    let shell_picker = settings_picker(
        app,
        "terminal_shell",
        210.0,
        &selected_shell_label,
        None,
        None,
        unavailable_shell.as_ref().map(|_| tokens.warning),
        trigger_tooltip,
        shell_options,
        |app, shell_id, _window, cx| match shell_id {
            None => app.remove_config_key("terminal", "shell", cx),
            Some(id) => {
                let literal = toml::Value::String(id.clone()).to_string();
                app.set_config_value("terminal", "shell", &literal, cx);
            }
        },
        tokens,
        cx,
    );

    let shell_desc = format!(
        "Default: {default_label}. Applies to new terminal tabs; running shells stay open."
    );
    let mut shell_card = grouped_card(tokens).child(setting_row(
        app,
        "Default shell",
        Some(&shell_desc),
        shell_picker,
        tokens,
    ));
    if let Some(missing) = unavailable_shell {
        let missing = app.state.shown(&sanitize_single_line(&missing));
        shell_card = shell_card.child(
            div()
                .w_full()
                .min_w_0()
                .px(px(11.0))
                .pt(px(2.0))
                .pb(px(8.0))
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.warning))
                .child(format!(
                    "Saved shell \"{missing}\" is not available on this machine. Choose a detected shell or System default for new terminals."
                )),
        );
    }

    let mut font_controls = div().flex().items_center().gap_1p5();
    if term_cfg.font_size.is_some() {
        font_controls = font_controls.child(
            option_pill(("term-font-reset", 0), "Match code", false, tokens).on_click(cx.listener(
                |app, _ev, _w, cx| {
                    app.remove_config_key("terminal", "font_size", cx);
                },
            )),
        );
    }
    font_controls = font_controls.child(stepper_pill(
        format!("{effective_font_size} px"),
        icon_pill(("term-font-size", 0), Icon::Minus, tokens).on_click(cx.listener(
            move |app, _ev, _w, cx| {
                let Some(next) = step_value(u64::from(effective_font_size), -1, 8..=32) else {
                    return;
                };
                app.set_config_value("terminal", "font_size", &next.to_string(), cx);
            },
        )),
        icon_pill(("term-font-size", 1), Icon::Plus, tokens).on_click(cx.listener(
            move |app, _ev, _w, cx| {
                let Some(next) = step_value(u64::from(effective_font_size), 1, 8..=32) else {
                    return;
                };
                app.set_config_value("terminal", "font_size", &next.to_string(), cx);
            },
        )),
        tokens,
    ));

    let cursor_options = [
        ("Block", TerminalCursorStyle::Block),
        ("Bar", TerminalCursorStyle::Bar),
        ("Underline", TerminalCursorStyle::Underline),
    ];
    let mut cursor_row = segmented_group(tokens);
    for (idx, (label, style)) in cursor_options.into_iter().enumerate() {
        let active = cursor_style == style;
        let literal = format!("\"{}\"", style.as_str());
        cursor_row = cursor_row.child(
            segment_pill(("term-cursor", idx), label, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("terminal", "cursor_style", &literal, cx);
                },
            )),
        );
    }

    let mut scrollback_row = segmented_group(tokens);
    for (idx, (label, lines)) in SCROLLBACK_PRESETS.into_iter().enumerate() {
        let active = term_cfg.scrollback_lines == lines;
        scrollback_row = scrollback_row.child(
            segment_pill(("term-scrollback", idx), label, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("terminal", "scrollback_lines", &lines.to_string(), cx);
                },
            )),
        );
    }

    let font_desc = if term_cfg.font_size.is_some() {
        "Custom terminal size. Reflows open terminals immediately."
    } else {
        "Follows Appearance monospace size. Reflows open terminals immediately."
    };

    let display_card = grouped_card(tokens)
        .child(setting_row(
            app,
            "Font size",
            Some(font_desc),
            font_controls,
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Cursor style",
            Some("Applies immediately to open and new terminals."),
            cursor_row,
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Scrollback limit",
            Some(&format!(
                "Retains up to {} output lines per terminal tab. Applies immediately.",
                term_cfg.scrollback_lines
            )),
            scrollback_row,
            tokens,
        ));

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading(
            "Terminal",
            "Shell, font, cursor, and scrollback defaults for the embedded terminal.",
            tokens,
        ))
        .child(preview_card)
        .child(group_label("New terminal sessions", tokens))
        .child(shell_card)
        .child(group_label("Display & scrollback", tokens))
        .child(display_card)
}
