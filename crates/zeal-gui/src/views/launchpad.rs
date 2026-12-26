//! Centered ~720px New-Chat launchpad canvas shown before the first message.

use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, composer};
use gpui::{Context, IntoElement, ParentElement, Styled, div, px};

pub(crate) fn render_launchpad(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px_6()
        .child(
            div()
                .w_full()
                .min_w_0()
                .max_w(px(720.0))
                .flex()
                .flex_col()
                .child(composer::render_composer(app, tokens, cx)),
        )
}
