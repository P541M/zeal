use super::{group_label, grouped_card, row_divider, section_heading};
use crate::actions::sanitize_single_line;
use crate::shortcuts::ShortcutAction;
use crate::theme::ThemeTokens;
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, px};

pub(super) fn render_keybindings_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    _cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let shortcuts = &app.state.shortcuts;
    let rows = ShortcutAction::ALL
        .map(|action| (action.label(), action.name(), shortcuts.label(action)))
        .into_iter()
        .chain([("Leave the terminal", "fixed", "F6".to_string())]);

    let mut table = grouped_card(tokens);
    for (idx, (label, name, keys)) in rows.enumerate() {
        if idx > 0 {
            table = table.child(row_divider(tokens));
        }
        table = table.child(
            div()
                .px_4()
                .py_2p5()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(label),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(10.5))
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(name),
                        ),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_hairline))
                        .bg(ThemeTokens::color(tokens.bg_canvas))
                        .font_family(MONO_FONT)
                        .text_size(px(11.0))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(keys),
                ),
        );
    }
    for (label, keys) in shortcuts.preset().movement_keys() {
        table = table.child(row_divider(tokens)).child(
            div()
                .px_4()
                .py_2p5()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .text_size(px(13.0))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(format!("{label} (not while typing)"))
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(11.0))
                        .child(*keys),
                ),
        );
    }
    for problem in shortcuts.problems() {
        table = table.child(row_divider(tokens)).child(
            div()
                .px_4()
                .py_2()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.warning))
                .child(format!("Not used: {}", sanitize_single_line(problem))),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Keybindings",
            "[keybindings] preset in Raw config.toml is standard, vim or emacs. Override any shortcut under [keybindings.bindings] (e.g. palette = \"ctrl+shift+p\").",
            tokens,
        ))
        .child(group_label("Keyboard shortcuts", tokens))
        .child(table)
}
