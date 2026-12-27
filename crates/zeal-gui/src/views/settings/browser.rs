use super::{group_label, grouped_card, section_heading, setting_row};
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div};

pub(super) fn render_browser_section(
    _app: &ZealGuiApp,
    tokens: &ThemeTokens,
    _cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Browser & Preview",
            "Integrated CDP automation and live preview.",
            tokens,
        ))
        .child(group_label("Roadmap", tokens))
        .child(
            grouped_card(tokens).child(setting_row(
                "Built-in Chromium CDP",
                Some("Live screencast preview and automation are planned for Phase 5. Attach an external browser MCP server under MCP Servers in the meantime."),
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.bg_canvas))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Phase 5"),
                tokens,
            )),
        )
}
