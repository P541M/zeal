//! Multi-line composer with `@` mention popover, `/` slash hint popover,
//! backend/model badge, Local/Worktree toggle, Git branch badge, dedicated
//! Autonomy / Workspace Trust popover selector, and dynamic circular context
//! window ring.

use crate::actions::{KeyTarget, sanitize_single_line};
use crate::anim::{context_ring_color, ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, caret_bar};
use gpui::{
    Animation, AnimationExt, Bounds, Context, FontWeight, HighlightStyle, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, PathBuilder, Pixels, Point, Styled, StyledText, canvas, div,
    point, prelude::*, px,
};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Instant;
use zeal_protocol::{AutonomyMode, CheckoutMode};

const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/compact", "Summarize older turns to save context"),
    ("/rewind", "Restore workspace and chat to a checkpoint"),
    ("/worktree", "Isolate edits in a managed Git worktree"),
    ("/mode", "Switch autonomy mode"),
];

struct AutonomyOptionMeta {
    mode: AutonomyMode,
    icon: Icon,
    title: &'static str,
    description: &'static str,
    warning_badge: Option<&'static str>,
}

const AUTONOMY_OPTIONS: &[AutonomyOptionMeta] = &[
    AutonomyOptionMeta {
        mode: AutonomyMode::Plan,
        icon: Icon::Lock,
        title: "Plan",
        description: "Read-only planning; asks before editing files or running commands.",
        warning_badge: None,
    },
    AutonomyOptionMeta {
        mode: AutonomyMode::Supervised,
        icon: Icon::Shield,
        title: "Supervised",
        description: "Run read-only tools automatically; ask before writes and shell commands.",
        warning_badge: None,
    },
    AutonomyOptionMeta {
        mode: AutonomyMode::AutoWorkspace,
        icon: Icon::ShieldExclamationPoint,
        title: "Auto",
        description: "Automatically edit files and run workspace commands without asking.",
        warning_badge: Some("Caution"),
    },
];

pub(crate) fn render_composer(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let model_label = state.model.as_deref().unwrap_or("default");
    let (mode_icon, mode_label, is_elevated_mode) = match state.autonomy_mode {
        AutonomyMode::Plan => (Icon::Lock, "Plan", false),
        AutonomyMode::Supervised => (Icon::Shield, "Supervised", false),
        AutonomyMode::AutoWorkspace => (Icon::ShieldExclamationPoint, "Auto", true),
        AutonomyMode::Yolo => (Icon::ShieldExclamationPoint, "Yolo", true),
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
    let ring_fill = app.context_ring_fill;

    let text_display = if state.composer_text.is_empty() {
        "Ask Zeal anything… (@ to mention, / for commands)".to_string()
    } else {
        state.composer_text.clone()
    };

    let compact = state.appearance.density.is_compact();
    let mode_icon_color = if is_elevated_mode {
        tokens.warning
    } else {
        tokens.text_secondary
    };
    let mode_text_color = if is_elevated_mode {
        tokens.warning
    } else {
        tokens.text_secondary
    };

    div()
        .relative()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1p5()
        // Chat input box: attached file chips on top, input in middle, circular
        // Attach (+) and Send buttons inline along the bottom.
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .p(px(if compact { 8.0 } else { 12.0 }))
                .rounded_2xl()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.bg_surface))
                .when(!state.attached_files.is_empty(), |box_el| {
                    let mut chips = div().flex().flex_wrap().items_center().gap_1p5();
                    for (idx, file) in state.attached_files.iter().enumerate() {
                        let icon = if file.is_image {
                            Icon::Image
                        } else {
                            Icon::FileText
                        };
                        let size_label = file.size_bytes.map(format_attachment_size);
                        chips = chips.child(
                            div()
                                .id(("attached-file-chip", idx))
                                .px_2()
                                .py_1()
                                .rounded_xl()
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_hairline))
                                .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(lucide_icon(icon, 13.0, tokens.text_secondary))
                                .child(
                                    div()
                                        .max_w(px(160.0))
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .truncate()
                                        .child(sanitize_single_line(&file.name)),
                                )
                                .when_some(size_label, |chip, sz| {
                                    chip.child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(sz),
                                    )
                                })
                                .child(
                                    div()
                                        .id(("remove-attached-file", idx))
                                        .cursor_pointer()
                                        .p_0p5()
                                        .rounded_full()
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            app.state.remove_attached_file(idx);
                                            cx.notify();
                                        })),
                                ),
                        );
                    }
                    box_el.child(chips)
                })
                .child({
                    let focused = state.key_target() == KeyTarget::Composer;
                    let is_empty = state.composer_text.is_empty();
                    let selection = app.composer_selected_range();
                    let input_content = if is_empty {
                        *app.composer_layout.borrow_mut() = None;
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_start()
                            .when(focused, |row| {
                                row.child(caret_bar(app.caret_visible, 16.0, tokens))
                            })
                            .child(div().flex_1().min_w_0().child(text_display))
                            .into_any_element()
                    } else {
                        let styled = if let Some(range) = selection.clone() {
                            StyledText::new(text_display).with_highlights([(
                                range,
                                HighlightStyle {
                                    background_color: Some(
                                        ThemeTokens::color(tokens.selection_bg()).into(),
                                    ),
                                    ..Default::default()
                                },
                            )])
                        } else {
                            StyledText::new(text_display)
                        };
                        *app.composer_layout.borrow_mut() = Some(styled.layout().clone());
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .child(div().min_w_0().child(styled))
                            .when(focused && selection.is_none(), |row| {
                                row.child(caret_bar(app.caret_visible, 16.0, tokens))
                            })
                            .into_any_element()
                    };

                    div()
                        .id("composer-input")
                        .cursor_text()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                                app.state.focus_composer();
                                app.last_caret_activity = Instant::now();
                                app.caret_visible = true;
                                let len = app.state.composer_text.len();
                                if len == 0 {
                                    app.composer_selection = None;
                                    app.composer_selecting = false;
                                } else if ev.click_count >= 3 {
                                    app.composer_selection = Some((0, len));
                                    app.composer_selecting = false;
                                } else {
                                    let idx = app.composer_index_for_position(ev.position);
                                    if ev.click_count == 2 {
                                        let (start, end) =
                                            word_bounds_at(&app.state.composer_text, idx);
                                        app.composer_selection = Some((start, end));
                                        app.composer_selecting = false;
                                    } else {
                                        app.composer_selection = Some((idx, idx));
                                        app.composer_selecting = true;
                                    }
                                }
                                cx.notify();
                            }),
                        )
                        .min_h(px(if compact { 28.0 } else { 38.0 }))
                        .text_sm()
                        .text_color(ThemeTokens::color(if is_empty {
                            tokens.text_muted
                        } else {
                            tokens.text_primary
                        }))
                        .child(input_content)
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .id("attach-files-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .size(px(30.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(lucide_icon(Icon::Plus, 15.0, tokens.text_secondary))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.open_attach_file_picker(cx);
                                })),
                        )
                        .child(
                            div()
                                .id("send-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .size(px(30.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.accent))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(lucide_icon(Icon::Send, 14.0, tokens.bg_canvas))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.submit_composer(cx);
                                })),
                        ),
                ),
        )
        // Indicators & controls bar sitting underneath the chat box
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .px_1()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(format!(
                                    "{} · {model_label}",
                                    state.active_backend.as_str()
                                )),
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
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(lucide_icon(Icon::GitBranch, 13.0, tokens.text_muted))
                                .child(sanitize_single_line(&branch_label)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        // Dedicated Autonomy / Workspace Trust selector trigger
                        .child(
                            div()
                                .id("autonomy-mode-btn")
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(if state.autonomy_menu_open {
                                    tokens.bg_surface_elevated
                                } else {
                                    tokens.bg_pill
                                }))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .text_color(ThemeTokens::color(mode_text_color))
                                .child(lucide_icon(mode_icon, 13.0, mode_icon_color))
                                .child(mode_label)
                                .when(is_elevated_mode, |btn| {
                                    btn.child(lucide_icon(
                                        Icon::TriangleExclamationPoint,
                                        12.0,
                                        tokens.warning,
                                    ))
                                })
                                .child(lucide_icon(Icon::ChevronDown, 12.0, tokens.text_muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        app.state.autonomy_menu_open =
                                            !app.state.autonomy_menu_open;
                                        if app.state.autonomy_menu_open {
                                            app.state.slash_open = false;
                                            app.state.mention_suggestions.clear();
                                        }
                                        cx.notify();
                                    }),
                                ),
                        )
                        // Dynamic animated circular context-window ring
                        .child(render_context_ring(ring_fill, tokens)),
                ),
        )
        // Floating popovers painted last so they always appear on top of the chat box.
        .when(!state.mention_suggestions.is_empty(), |el| {
            el.child(render_mention_popover(app, tokens, cx))
        })
        .when(
            state.slash_open && state.mention_suggestions.is_empty(),
            |el| el.child(render_slash_popover(app, tokens, cx)),
        )
        .when(state.autonomy_menu_open, |el| {
            el.child(render_autonomy_popover(app, tokens, cx))
        })
}

/// Renders a dynamic circular progress ring for the token context window:
/// green until the last 20% (`< 0.80`), yellow in the last 20% (`0.80..0.95`),
/// and red in the last 5% (`>= 0.95`).
fn render_context_ring(fill_fraction: f32, tokens: &ThemeTokens) -> impl IntoElement {
    let clamped = fill_fraction.clamp(0.0, 1.0);
    let track_color = ThemeTokens::color(tokens.bg_pill);
    let fill_color = ThemeTokens::color(context_ring_color(clamped, tokens));

    div()
        .id("context-usage-ring")
        .w(px(18.0))
        .h(px(18.0))
        .flex_shrink_0()
        .child(
            canvas(
                |_bounds, _window, _cx| {},
                move |bounds: Bounds<Pixels>, _, window, _cx| {
                    let center = bounds.center();
                    let radius = (f32::from(bounds.size.width).min(f32::from(bounds.size.height))
                        * 0.5
                        - 2.0)
                        .max(2.0);
                    let stroke = px(2.5);

                    if let Some(track) = build_arc_path(center, radius, stroke, -FRAC_PI_2, TAU, 48)
                    {
                        window.paint_path(track, track_color);
                    }
                    if clamped > 0.002 {
                        let sweep = (clamped * TAU).max(0.18);
                        if let Some(arc) =
                            build_arc_path(center, radius, stroke, -FRAC_PI_2, sweep, 48)
                        {
                            window.paint_path(arc, fill_color);
                        }
                    }
                },
            )
            .size_full(),
        )
}

fn build_arc_path(
    center: Point<Pixels>,
    radius: f32,
    stroke_width: Pixels,
    start_angle: f32,
    sweep_angle: f32,
    max_segments: usize,
) -> Option<gpui::Path<Pixels>> {
    let sweep = sweep_angle.clamp(0.0, TAU);
    if sweep <= 0.001 || radius <= 0.0 {
        return None;
    }
    let steps = ((sweep / TAU) * (max_segments as f32)).ceil().max(4.0) as usize;
    let cx = f32::from(center.x);
    let cy = f32::from(center.y);

    let mut builder = PathBuilder::stroke(stroke_width);
    for step in 0..=steps {
        let angle = start_angle + sweep * (step as f32 / steps as f32);
        let pt = point(px(cx + radius * angle.cos()), px(cy + radius * angle.sin()));
        if step == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    if sweep >= TAU - 0.001 {
        builder.close();
    }
    builder.build().ok()
}

fn render_autonomy_popover(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let current = app.state.autonomy_mode;
    let restricted = app
        .state
        .trust_banner
        .as_ref()
        .is_some_and(|banner| banner.is_restricted());
    let dur = popup_duration(app.state.appearance.reduced_motion);

    let popover_bg = tokens.popover_bg();
    let mut card = div()
        .id("autonomy-popover")
        .occlude()
        .absolute()
        .bottom(px(36.0))
        .right(px(0.0))
        .w(px(336.0))
        .p_2p5()
        .rounded_2xl()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(popover_bg))
        .shadow_lg()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                cx.stop_propagation();
            }),
        )
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .px_2()
                .pt_0p5()
                .pb_1()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("This Conversation · Workspace Trust"),
        );

    for (idx, opt) in AUTONOMY_OPTIONS.iter().enumerate() {
        let selected = current == opt.mode
            || (opt.mode == AutonomyMode::AutoWorkspace && current == AutonomyMode::Yolo);
        let mode = opt.mode;
        let is_caution = opt.warning_badge.is_some();
        let icon_color = if is_caution {
            tokens.warning
        } else if selected {
            tokens.text_primary
        } else {
            tokens.text_secondary
        };

        card = card.child(
            div()
                .id(("autonomy-opt", idx))
                .cursor_pointer()
                .px_2p5()
                .py_2()
                .rounded_lg()
                .bg(ThemeTokens::color(if selected {
                    tokens.bg_pill
                } else {
                    popover_bg
                }))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                .flex()
                .items_start()
                .gap_2p5()
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.set_autonomy_mode(mode, cx);
                }))
                .child(
                    div()
                        .pt_0p5()
                        .child(lucide_icon(opt.icon, 15.0, icon_color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(if selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(opt.title),
                                )
                                .when_some(opt.warning_badge, |row, badge| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(ThemeTokens::color(tokens.bg_surface))
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.warning))
                                            .child(lucide_icon(
                                                Icon::TriangleExclamationPoint,
                                                11.0,
                                                tokens.warning,
                                            ))
                                            .child(badge),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(opt.description),
                        ),
                )
                .when(selected, |row| {
                    row.child(
                        div()
                            .pt_0p5()
                            .child(lucide_icon(Icon::Check, 14.0, tokens.accent)),
                    )
                }),
        );
    }

    if restricted {
        card = card.child(
            div()
                .mt_1()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.bg_surface))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.warning))
                .child(lucide_icon(
                    Icon::TriangleExclamationPoint,
                    13.0,
                    tokens.warning,
                ))
                .child("Untrusted project config restricts execution to Plan mode."),
        );
    }

    card.with_animation(
        "autonomy-popover-enter",
        Animation::new(dur).with_easing(ease_out_cubic),
        |el, delta| el.opacity(delta).bottom(px(36.0 - (1.0 - delta) * 6.0)),
    )
}

fn render_mention_popover(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let dur = popup_duration(app.state.appearance.reduced_motion);
    let mut list = div()
        .occlude()
        .absolute()
        .bottom(px(110.0))
        .left(px(0.0))
        .w(px(360.0))
        .p_2()
        .rounded_2xl()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_lg()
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

    list.with_animation(
        "mention-popover-enter",
        Animation::new(dur).with_easing(ease_out_cubic),
        |el, delta| el.opacity(delta).bottom(px(110.0 - (1.0 - delta) * 6.0)),
    )
}

fn render_slash_popover(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let dur = popup_duration(app.state.appearance.reduced_motion);
    let mut list = div()
        .occlude()
        .absolute()
        .bottom(px(110.0))
        .left(px(0.0))
        .w(px(320.0))
        .p_2()
        .rounded_2xl()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_lg()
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

    list.with_animation(
        "slash-popover-enter",
        Animation::new(dur).with_easing(ease_out_cubic),
        |el, delta| el.opacity(delta).bottom(px(110.0 - (1.0 - delta) * 6.0)),
    )
}

fn word_bounds_at(text: &str, index: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return (0, 0);
    }
    let mut start = index.min(len);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = start;
    while start > 0 {
        let prev = text[..start].chars().next_back().unwrap_or(' ');
        if prev.is_whitespace() {
            break;
        }
        start -= prev.len_utf8();
    }
    while end < len {
        let next = text[end..].chars().next().unwrap_or(' ');
        if next.is_whitespace() {
            break;
        }
        end += next.len_utf8();
    }
    (start, end)
}

fn format_attachment_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
