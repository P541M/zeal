//! Centered ~720px New-Chat launchpad canvas shown before the first message.

use crate::actions::sanitize_single_line;
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, composer};
use gpui::{Context, IntoElement, ParentElement, Styled, div, px};

pub(crate) fn render_launchpad(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let info = app.state.workspace_info.as_ref();
    let repo_name = info.map(|i| i.repo_name()).unwrap_or_else(|| {
        std::path::Path::new(&app.state.workspace_root)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| app.state.workspace_root.clone())
    });
    let hostname = info
        .map(|i| i.hostname.clone())
        .unwrap_or_else(|| "local".to_string());
    let branch_label = info
        .and_then(|i| i.git_branch.clone())
        .unwrap_or_else(|| "no git".to_string());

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
                .gap_4()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xl()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(sanitize_single_line(&format!("{repo_name} @ {hostname}"))),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(format!(
                                    "Branch: {} · Press Enter to start, @ to mention files/symbols, / for commands",
                                    sanitize_single_line(&branch_label)
                                )),
                        ),
                )
                .child(composer::render_composer(app, tokens, cx)),
        )
}
