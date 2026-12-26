//! Multi-line composer with `@` mention popover, `/` slash hint popover,
//! backend/model/mode selector pill, Local/Worktree toggle, Git branch badge,
//! and `◔` context window gauge ring.

use crate::actions::{KeyTarget, sanitize_single_line};
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{AutonomyMode, CheckoutMode};

const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/compact", "Summarize older turns to save context"),
    ("/rewind", "Restore workspace and chat to a checkpoint"),
    ("/worktree", "Isolate edits in a managed Git worktree"),
    ("/mode", "Switch autonomy mode"),
];

pub(crate) fn render_composer(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let model_label = state.model.as_deref().unwrap_or("default");
    let mode_label = match state.autonomy_mode {
        AutonomyMode::Plan => "Plan",
        AutonomyMode::Supervised => "Supervised",
        AutonomyMode::AutoWorkspace => "Auto",
        AutonomyMode::Yolo => "Yolo",
    };
    let checkout_label = match state.checkout_mode {
        CheckoutMode::Local => "Local checkout",
        CheckoutMode::Worktree => "Worktree",
    };
    let branch_label = match state.workspace_info.as_ref() {
        Some(info) if !info.is_git_repo => "no git".to_string(),
        Some(info) => info
            .git_branch
            .clone()
            .unwrap_or_else(|| "detached".to_string()),
        None => "no git".to_string(),
    };
    let gauge_pct = (state.context_gauge.fill_fraction() * 100.0).round() as u32;

    let text_display = if state.composer_text.is_empty() {
        "Ask Zeal anything… (@ to mention, / for commands)".to_string()
    } else {
        state.composer_text.clone()
    };

    let compact = state.appearance.density.is_compact();

    div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(if compact { 6.0 } else { 8.0 }))
        .p(px(if compact { 8.0 } else { 12.0 }))
        .rounded_xl()
        .border_1()
        .border_color(ThemeTokens::color(
            if state.key_target() == KeyTarget::Composer {
                tokens.accent
            } else {
                tokens.border_hairline
            },
        ))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .when(!state.mention_suggestions.is_empty(), |el| {
            el.child(render_mention_popover(app, tokens, cx))
        })
        .when(
            state.slash_open && state.mention_suggestions.is_empty(),
            |el| el.child(render_slash_popover(tokens, cx)),
        )
        .child(
            div()
                .id("composer-input")
                .cursor_text()
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.focus_composer();
                    cx.notify();
                }))
                .min_h(px(if compact { 32.0 } else { 44.0 }))
                .text_sm()
                .text_color(ThemeTokens::color(if state.composer_text.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .child(text_display),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .pt_1()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id("cycle-mode-pill")
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(format!(
                                    "{} · {model_label} · {mode_label}",
                                    state.active_backend.as_str()
                                ))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.cycle_autonomy_mode(cx);
                                })),
                        )
                        .child(
                            div()
                                .id("toggle-checkout")
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(checkout_label)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    let next = match app.state.checkout_mode {
                                        CheckoutMode::Local => CheckoutMode::Worktree,
                                        CheckoutMode::Worktree => CheckoutMode::Local,
                                    };
                                    app.state.set_checkout_mode(next);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(format!("⎇ {}", sanitize_single_line(&branch_label))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(format!(
                                    "{} {gauge_pct}%",
                                    state.context_gauge.ring_glyph()
                                )),
                        )
                        .child(
                            div()
                                .id("send-btn")
                                .cursor_pointer()
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .bg(ThemeTokens::color(tokens.accent))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.bg_canvas))
                                .child("Send")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.submit_composer(cx);
                                })),
                        ),
                ),
        )
}

fn render_mention_popover(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let mut list = div()
        .occlude()
        .absolute()
        .bottom(px(110.0))
        .left(px(0.0))
        .w(px(360.0))
        .p_2()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
        .flex()
        .flex_col()
        .gap_1();

    for (idx, item) in app.state.mention_suggestions.iter().enumerate() {
        let selected = idx == app.state.mention_selected;
        let insert = item.insert_text.clone();
        list = list.child(
            div()
                .id(("mention-row", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(ThemeTokens::color(if selected {
                    tokens.accent_soft
                } else {
                    tokens.bg_surface_elevated
                }))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.accept_mention(&insert);
                    cx.notify();
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(sanitize_single_line(&item.label)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(sanitize_single_line(&item.detail)),
                ),
        );
    }

    list
}

fn render_slash_popover(tokens: &ThemeTokens, cx: &mut Context<ZealGuiApp>) -> impl IntoElement {
    let mut list = div()
        .occlude()
        .absolute()
        .bottom(px(110.0))
        .left(px(0.0))
        .w(px(320.0))
        .p_2()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
        .flex()
        .flex_col()
        .gap_1();

    for (idx, (cmd, desc)) in SLASH_COMMANDS.iter().enumerate() {
        let cmd_owned = (*cmd).to_string();
        list = list.child(
            div()
                .id(("slash-row", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.composer_text = format!("{cmd_owned} ");
                    app.state.slash_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(*cmd),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(*desc),
                ),
        );
    }

    list
}
