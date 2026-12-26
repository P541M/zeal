//! Command Palette (`Ctrl/Cmd+K`) modal overlay (virtualized for 20,000+ items)
//! and in-window confirmation dialog for destructive/mutating actions.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::palette::PaletteAction;
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, caret_bar};
use gpui::{
    Animation, AnimationExt, Context, IntoElement, ParentElement, Styled, div, prelude::*, px,
    uniform_list,
};

fn icon_for_palette_action(action: &PaletteAction) -> Icon {
    match action {
        PaletteAction::NewSession => Icon::Plus,
        PaletteAction::SwitchSession(_) => Icon::MessageSquarePlus,
        PaletteAction::OpenSideChat => Icon::MessageSquarePlus,
        PaletteAction::OpenDiffs => Icon::FileDiff,
        PaletteAction::OpenFiles | PaletteAction::OpenFile(_) => Icon::File,
        PaletteAction::OpenCheckpoints => Icon::Clock,
        PaletteAction::OpenTerminal => Icon::SquareTerminal,
        PaletteAction::ToggleLeftPane => Icon::PanelLeft,
        PaletteAction::ToggleRightPane => Icon::PanelRight,
        PaletteAction::ToggleFocusMode => Icon::Square,
        PaletteAction::SwitchBackendHandoff => Icon::ArrowRight,
        PaletteAction::SetAutonomyMode(_) => Icon::Shield,
        PaletteAction::CompactSession => Icon::Archive,
        PaletteAction::OpenSettings
        | PaletteAction::OpenSettingsSection(_)
        | PaletteAction::OpenRawConfig
        | PaletteAction::OpenProfile
        | PaletteAction::OpenSkillsHub => Icon::Settings,
    }
}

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

    let filtered: Vec<(Icon, String, String, Option<String>)> = palette
        .filtered_items()
        .into_iter()
        .map(|item| {
            let category = match &item.action {
                PaletteAction::SwitchSession(_) => "Thread".to_string(),
                _ => sanitize_single_line(&item.category),
            };
            (
                icon_for_palette_action(&item.action),
                category,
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
            .px_3()
            .py_6()
            .flex()
            .justify_center()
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
                        let (icon, cat, label, shortcut) = &filtered[idx];
                        let is_sel = idx == selected;
                        let icon_color = if is_sel {
                            tokens_copy.accent
                        } else {
                            tokens_copy.text_muted
                        };
                        div()
                            .id(("palette-row", idx))
                            .cursor_pointer()
                            .w_full()
                            .h(px(36.0))
                            .px_3()
                            .rounded_xl()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .when(is_sel, |row| {
                                row.bg(ThemeTokens::color(tokens_copy.bg_surface_elevated))
                            })
                            .hover(|s| s.bg(ThemeTokens::color(tokens_copy.bg_surface_elevated)))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.confirm_palette_index(idx, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2p5()
                                    .child(lucide_icon(*icon, 15.0, icon_color))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_sm()
                                            .text_color(ThemeTokens::color(
                                                tokens_copy.text_primary,
                                            ))
                                            .truncate()
                                            .child(label.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                            .child(cat.clone()),
                                    )
                                    .when_some(shortcut.clone(), |row, sc| {
                                        row.child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens_copy.text_secondary,
                                                ))
                                                .child(sc),
                                        )
                                    }),
                            )
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .h(px(324.0))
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
                .w(px(560.0))
                .max_w(px(560.0))
                .p_2()
                .rounded_2xl()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.popover_bg()))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_1()
                .on_click(cx.listener(|_app, _ev, _w, cx| {
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .px_3()
                        .py_2p5()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .text_sm()
                        .text_color(ThemeTokens::color(if query.is_empty() {
                            tokens.text_muted
                        } else {
                            tokens.text_primary
                        }))
                        .child(lucide_icon(Icon::Search, 16.0, tokens.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .when(query.is_empty(), |row| {
                                    row.child(caret_bar(app.caret_visible, 16.0, tokens))
                                        .child(query_display.clone())
                                })
                                .when(!query.is_empty(), |row| {
                                    row.child(query_display).child(caret_bar(
                                        app.caret_visible,
                                        16.0,
                                        tokens,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Esc"),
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
    let confirm_label = pending.confirm_label();
    let is_auto_warning = matches!(
        pending,
        crate::actions::PendingConfirmation::EnableAutoMode { .. }
    );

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
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.cancel_confirmation();
                cx.notify();
            }))
            .child(
                div()
                    .id("confirm-dialog")
                    .w(px(440.0))
                    .p_4()
                    .rounded_2xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.popover_bg()))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .on_click(cx.listener(|_app, _ev, _w, cx| {
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(lucide_icon(
                                Icon::TriangleExclamationPoint,
                                16.0,
                                if is_auto_warning {
                                    tokens.warning
                                } else {
                                    tokens.danger
                                },
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(title),
                            ),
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
                            .pt_1()
                            .child(
                                div()
                                    .id("confirm-cancel-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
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
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(ThemeTokens::color(if is_auto_warning {
                                        tokens.warning
                                    } else {
                                        tokens.danger
                                    }))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.bg_canvas))
                                    .child(confirm_label)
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
