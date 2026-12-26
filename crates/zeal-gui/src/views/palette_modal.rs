//! Command Palette (`Ctrl/Cmd+K`) modal overlay (virtualized for 20,000+ items)
//! and in-window confirmation dialog for destructive/mutating actions.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, caret_bar};
use gpui::{
    Animation, AnimationExt, Context, IntoElement, ParentElement, Styled, div, prelude::*, px,
    uniform_list,
};

pub(crate) fn render_palette_modal(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let palette = &app.state.palette;
    let query = palette.query();
    let query_display = if query.is_empty() {
        "Search threads, settings, commands, or files…".to_string()
    } else {
        query.to_string()
    };

    let filtered: Vec<(String, String, Option<String>)> = palette
        .filtered_items()
        .into_iter()
        .map(|item| {
            (
                sanitize_single_line(&item.category),
                sanitize_single_line(&item.label),
                item.shortcut.as_deref().map(sanitize_single_line),
            )
        })
        .collect();
    let selected = palette.selected_index();
    let count = filtered.len();
    let tokens_copy = *tokens;

    let list_el = if count == 0 {
        div()
            .p_3()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child("No matching threads, settings, commands, or files.")
            .into_any_element()
    } else {
        uniform_list(
            "palette-items-list",
            count,
            cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|idx| {
                        let (cat, label, shortcut) = &filtered[idx];
                        let is_sel = idx == selected;
                        div()
                            .id(("palette-row", idx))
                            .cursor_pointer()
                            .w_full()
                            .h(px(30.0))
                            .px_2p5()
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .bg(ThemeTokens::color(if is_sel {
                                tokens_copy.accent_soft
                            } else {
                                tokens_copy.bg_surface_elevated
                            }))
                            .hover(|s| s.bg(ThemeTokens::color(tokens_copy.bg_pill)))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.confirm_palette_index(idx, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(ThemeTokens::color(tokens_copy.bg_pill))
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                            .child(cat.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(
                                                tokens_copy.text_primary,
                                            ))
                                            .truncate()
                                            .child(label.clone()),
                                    ),
                            )
                            .when_some(shortcut.clone(), |row, sc| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                        .child(sc),
                                )
                            })
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .h(px(300.0))
        .w_full()
        .into_any_element()
    };

    let dur = popup_duration(app.state.appearance.reduced_motion);

    div()
        .id("palette-backdrop")
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(ThemeTokens::color(0x00000066))
        .flex()
        .items_start()
        .justify_center()
        .pt(px(72.0))
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.close_palette(cx);
        }))
        .child(
            div()
                .id("palette-dialog")
                .w(px(520.0))
                .max_w(px(520.0))
                .p_3()
                .rounded_2xl()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.popover_bg()))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_2()
                .on_click(cx.listener(|_app, _ev, _w, cx| {
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .px_2p5()
                        .py_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_hairline))
                        .bg(ThemeTokens::color(tokens.bg_surface))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .text_color(ThemeTokens::color(if query.is_empty() {
                            tokens.text_muted
                        } else {
                            tokens.text_primary
                        }))
                        .child(lucide_icon(Icon::Search, 14.0, tokens.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .when(query.is_empty(), |row| {
                                    row.child(caret_bar(app.caret_visible, 15.0, tokens))
                                        .child(query_display.clone())
                                })
                                .when(!query.is_empty(), |row| {
                                    row.child(query_display).child(caret_bar(
                                        app.caret_visible,
                                        15.0,
                                        tokens,
                                    ))
                                }),
                        ),
                )
                .child(list_el)
                .with_animation(
                    "palette-dialog-enter",
                    Animation::new(dur).with_easing(ease_out_cubic),
                    |el, delta| el.opacity(delta).mt(px((1.0 - delta) * -10.0)),
                ),
        )
        .with_animation(
            "palette-backdrop-enter",
            Animation::new(dur).with_easing(ease_out_cubic),
            |el, delta| el.opacity(delta),
        )
}

pub(crate) fn render_confirmation_modal(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    let pending = app.state.pending_confirmation.as_ref()?;
    let title = pending.title();
    let description = pending.description();

    let dur = popup_duration(app.state.appearance.reduced_motion);

    Some(
        div()
            .id("confirm-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(ThemeTokens::color(0x00000077))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("confirm-dialog")
                    .w(px(420.0))
                    .p_4()
                    .rounded_2xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.warning))
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(description),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("confirm-cancel-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Cancel")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.cancel_confirmation();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("confirm-ok-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(ThemeTokens::color(tokens.danger))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.bg_canvas))
                                    .child("Confirm")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.confirm_pending_action(cx);
                                    })),
                            ),
                    )
                    .with_animation(
                        "confirm-dialog-enter",
                        Animation::new(dur).with_easing(ease_out_cubic),
                        |el, delta| el.opacity(delta).mt(px((1.0 - delta) * 10.0)),
                    ),
            )
            .with_animation(
                "confirm-backdrop-enter",
                Animation::new(dur).with_easing(ease_out_cubic),
                |el, delta| el.opacity(delta),
            ),
    )
}
