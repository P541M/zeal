use super::{
    group_label, grouped_card, keycap, option_pill, row_divider, section_heading, setting_row,
};
use crate::actions::sanitize_single_line;
use crate::shortcuts::{Preset, ShortcutAction};
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, text_tooltip};
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*};

pub(super) fn render_keybindings_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let shortcuts = &app.state.shortcuts;
    let preset = match shortcuts.preset() {
        Preset::Standard => "Standard",
        Preset::Vim => "Vim",
        Preset::Emacs => "Emacs",
    };
    let mut page = div().flex().flex_col().gap_2().child(section_heading(
        "Shortcuts",
        &format!("{preset} preset · Desktop shortcuts pause while the terminal has focus."),
        tokens,
    ));

    if !shortcuts.problems().is_empty() {
        let mut issues = grouped_card(tokens);
        for problem in shortcuts.problems() {
            issues = issues.child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(ThemeTokens::color(tokens.warning))
                    .child(sanitize_single_line(problem)),
            );
        }
        page = page
            .child(group_label("Overrides Zeal couldn't apply", tokens))
            .child(issues);
    }

    use ShortcutAction::{FocusMode, LeftPane, NewSession, Palette, RightPane, Settings};
    for (heading, actions) in [
        ("Chats and commands", [NewSession, Palette, Settings]),
        ("Workspace", [LeftPane, RightPane, FocusMode]),
    ] {
        let mut rows = grouped_card(tokens);
        for (idx, action) in actions.into_iter().enumerate() {
            if idx > 0 {
                rows = rows.child(row_divider(tokens));
            }
            let keys = shortcuts.label(action);
            #[cfg(target_os = "macos")]
            let keys = keys.replacen("Ctrl+", "Cmd+", 1);
            rows = rows.child(
                setting_row(app, action.label(), None, keycap(&keys, tokens), tokens)
                    .id(("shortcut", action as usize))
                    .tooltip(text_tooltip(
                        format!("Config key · {}", action.name()),
                        tokens,
                    )),
            );
        }
        page = page.child(group_label(heading, tokens)).child(rows);
    }

    let mut navigation = grouped_card(tokens).child(setting_row(
        app,
        "Leave the terminal",
        Some("Fixed shortcut"),
        keycap("F6", tokens),
        tokens,
    ));
    for &(label, keys) in shortcuts.preset().movement_keys() {
        navigation = navigation.child(row_divider(tokens)).child(setting_row(
            app,
            label,
            Some("Outside text inputs"),
            keycap(keys, tokens),
            tokens,
        ));
    }
    page.child(group_label("Navigation", tokens))
        .child(navigation)
        .child(group_label("Customize", tokens))
        .child(grouped_card(tokens).child(setting_row(
            app,
            "Preset and overrides",
            Some("Set preset under [keybindings] to standard, vim or emacs. Add shortcuts under [keybindings.bindings], such as palette = \"ctrl+shift+p\". Remove an override to restore its preset shortcut."),
            option_pill(("edit-shortcuts", 0), "Edit config.toml", false, tokens)
                .on_click(cx.listener(|app, _, _, cx| {
                    app.open_settings_raw();
                    cx.notify();
                })),
            tokens,
        )))
}
