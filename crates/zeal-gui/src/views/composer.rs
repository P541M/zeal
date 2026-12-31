//! Multi-line composer with `@` mention popover, `/` slash hint popover,
//! backend/model badge, Local/Worktree toggle, Git branch badge, dedicated
//! Autonomy / Workspace Trust popover selector, and dynamic circular context
//! window ring.

use crate::actions::{KeyTarget, sanitize_single_line};
use crate::anim::{
    ComposerDockGeometry, MODEL_POPUP_DURATION, context_ring_color, ease_out_cubic,
    lerp_packed_rgba, nearest_stop_index, popup_duration, slider_fraction_from_x, stop_fraction,
    thermal_color_at_fraction, thermal_matrix_cell, thermal_text_color, with_packed_alpha,
};
use crate::icons::{Icon, lucide_icon, provider_logo};
use crate::models::{ReasoningLevel, filter_provider_groups};
use crate::settings_model::SettingsSection;
use crate::text_cursor::caret_index;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::branch_picker::render_branch_picker;
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Animation, AnimationExt, Bounds, BoxShadow, Context, Corner, Corners, Edges, FontWeight,
    HighlightStyle, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement,
    PathBuilder, Pixels, Point, Styled, StyledText, anchored, canvas, deferred, div, point,
    prelude::*, px, quad, relative, rgba, size,
};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Instant;
use zeal_protocol::AutonomyMode;

const COMPOSER_MODEL_MAX_W_PX: f32 = 220.0;
const COMPOSER_BRANCH_MAX_W_PX: f32 = 180.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ComposerViewportInput {
    pub conversation_w: f32,
    pub conversation_h: f32,
    pub rem_size_px: f32,
    pub compact: bool,
    pub is_launchpad: bool,
    pub has_launchpad_pills: bool,
    pub has_pending_approval: bool,
    pub has_session_plan: bool,
    pub has_provider_off_notice: bool,
    pub has_attachments: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ComposerViewportBudget {
    pub min_editor_h: f32,
    pub max_editor_h: f32,
    pub max_chips_h: f32,
}

/// Computes the natural resting minimum and bounded scroll maximum for the
/// main composer editor and its wrapped attachment chips so action buttons,
/// footer metadata, and any pending permission controls stay reachable.
pub(crate) fn compute_composer_viewport(input: &ComposerViewportInput) -> ComposerViewportBudget {
    let min_editor_h = if input.compact { 28.0 } else { 36.0 };
    let rem_scale = if input.rem_size_px.is_finite() && input.rem_size_px > 0.0 {
        (input.rem_size_px / 16.0).clamp(0.75, 2.5)
    } else {
        1.0
    };
    let default_chips_h = (68.0 * rem_scale).round();

    let conv_h = if input.conversation_h.is_finite() && input.conversation_h > 0.0 {
        input.conversation_h
    } else {
        return ComposerViewportBudget {
            min_editor_h,
            max_editor_h: if input.is_launchpad {
                280.0_f32
            } else {
                220.0_f32
            }
            .max(min_editor_h),
            max_chips_h: default_chips_h,
        };
    };
    let conv_w = if input.conversation_w.is_finite() && input.conversation_w > 0.0 {
        input.conversation_w
    } else {
        720.0
    };
    // Center column has px_6 (24px * 2 = 48px) outer padding and caps at 720px.
    let composer_w = (conv_w - 48.0 * rem_scale).clamp(160.0, 720.0);

    let outer_and_transcript_h = if input.is_launchpad {
        let pills_h = if input.has_launchpad_pills {
            44.0 * rem_scale
        } else {
            0.0
        };
        32.0 * rem_scale + pills_h
    } else {
        let min_transcript_h = if conv_h > 300.0 {
            (conv_h * 0.28).clamp(84.0, 180.0)
        } else {
            conv_h * 0.20
        };
        24.0 * rem_scale + min_transcript_h
    };

    let approval_h = if input.has_pending_approval {
        220.0 * rem_scale
    } else {
        0.0
    };
    let plan_h = if input.has_session_plan {
        52.0 * rem_scale
    } else {
        0.0
    };
    let provider_notice_h = if input.has_provider_off_notice {
        32.0 * rem_scale
    } else {
        0.0
    };

    // Composer card vertical padding + border + gap + action row (28px).
    let box_chrome_h = if input.compact { 22.0 } else { 30.0 } + 28.0 + 10.0 * rem_scale;

    // Metadata footer below the composer box; wraps to 2+ rows in narrow panes
    // or at larger text scales.
    let footer_rows_h = if composer_w < 320.0 * rem_scale {
        96.0 * rem_scale
    } else if composer_w < 540.0 * rem_scale {
        64.0 * rem_scale
    } else {
        34.0 * rem_scale
    };
    let footer_h = 8.0 * rem_scale + footer_rows_h;

    let reserved_h =
        outer_and_transcript_h + approval_h + plan_h + provider_notice_h + box_chrome_h + footer_h;

    let remaining = (conv_h - reserved_h).max(min_editor_h);

    let (max_chips_h, editor_available) = if input.has_attachments {
        let chip_gap = 10.0 * rem_scale;
        let chips_cap = ((remaining - min_editor_h - chip_gap).max(0.0) * 0.35)
            .clamp(32.0, 76.0 * rem_scale)
            .round();
        let avail = (remaining - chips_cap - chip_gap).max(min_editor_h);
        (chips_cap, avail)
    } else {
        (default_chips_h, remaining)
    };

    let proportion_cap = if input.is_launchpad {
        (conv_h * 0.48).clamp(160.0, 360.0)
    } else {
        (conv_h * 0.38).clamp(120.0, 280.0)
    };

    let max_editor_h = editor_available
        .min(proportion_cap)
        .max(min_editor_h)
        .floor();

    ComposerViewportBudget {
        min_editor_h,
        max_editor_h,
        max_chips_h,
    }
}

/// Computes the vertical `ScrollHandle` offset (`<= 0.0`) that keeps the active
/// caret line visible inside the composer viewport without jumping when already
/// in view.
pub(crate) fn compute_caret_scroll_offset(
    current_y: f32,
    max_offset_height: f32,
    viewport_top: f32,
    viewport_height: f32,
    caret_top: f32,
    caret_height: f32,
) -> f32 {
    let max_scroll = if max_offset_height.is_finite() {
        max_offset_height.max(0.0)
    } else {
        0.0
    };
    if max_scroll <= 0.0 || !viewport_height.is_finite() || viewport_height <= 0.0 {
        return 0.0;
    }
    let clamped_current = if current_y.is_finite() {
        current_y.clamp(-max_scroll, 0.0)
    } else {
        0.0
    };
    if !viewport_top.is_finite() || !caret_top.is_finite() || !caret_height.is_finite() {
        return clamped_current;
    }

    let caret_h = caret_height.max(1.0);
    let pad = (caret_h * 0.25)
        .min(6.0)
        .min((viewport_height - caret_h).max(0.0) * 0.5);
    let vp_top = viewport_top + pad;
    let vp_bottom = viewport_top + viewport_height - pad;
    let caret_bottom = caret_top + caret_h;

    let desired = if caret_top < vp_top {
        clamped_current + (vp_top - caret_top)
    } else if caret_bottom > vp_bottom {
        clamped_current - (caret_bottom - vp_bottom)
    } else {
        clamped_current
    };

    desired.clamp(-max_scroll, 0.0)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ComposerViewportSnapshot {
    pub width: f32,
    pub height: f32,
    pub caret_visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ComposerScrollPlan {
    pub target_y: f32,
    pub next_snapshot: ComposerViewportSnapshot,
}

/// Plans the vertical scroll offset on layout/paint.
///
/// Reveals the caret whenever `reveal_caret` is explicitly requested or when the
/// editor viewport resizes (window resize or pane toggle) while the caret was
/// previously visible inside the viewport. Otherwise preserves manual scroll
/// position, clamping only if `max_offset_height` shrank.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_composer_scroll_on_layout(
    prev: Option<ComposerViewportSnapshot>,
    reveal_caret: bool,
    current_y: f32,
    max_offset_height: f32,
    viewport_top: f32,
    viewport_width: f32,
    viewport_height: f32,
    caret: Option<(f32, f32)>,
) -> ComposerScrollPlan {
    let max_scroll = if max_offset_height.is_finite() {
        max_offset_height.max(0.0)
    } else {
        0.0
    };
    let clamped_current = if current_y.is_finite() {
        current_y.clamp(-max_scroll, 0.0)
    } else {
        0.0
    };
    let resized = prev.is_some_and(|p| {
        (p.width - viewport_width).abs() > 0.5 || (p.height - viewport_height).abs() > 0.5
    });
    let prev_caret_visible = prev.is_some_and(|p| p.caret_visible);
    let should_reveal = reveal_caret || (resized && prev_caret_visible);

    let target_y = if should_reveal {
        if let Some((caret_top, caret_h)) = caret {
            compute_caret_scroll_offset(
                clamped_current,
                max_scroll,
                viewport_top,
                viewport_height,
                caret_top,
                caret_h,
            )
        } else {
            clamped_current
        }
    } else {
        clamped_current
    };

    let caret_visible = if let Some((caret_top, caret_h)) = caret
        && viewport_top.is_finite()
        && viewport_height.is_finite()
        && viewport_height > 0.0
        && caret_top.is_finite()
        && caret_h.is_finite()
    {
        let shift = if current_y.is_finite() {
            target_y - current_y
        } else {
            0.0
        };
        let after_top = caret_top + shift;
        let after_bottom = after_top + caret_h.max(1.0);
        after_top >= viewport_top - 1.0 && after_bottom <= viewport_top + viewport_height + 1.0
    } else {
        false
    };

    ComposerScrollPlan {
        target_y,
        next_snapshot: ComposerViewportSnapshot {
            width: viewport_width,
            height: viewport_height,
            caret_visible,
        },
    }
}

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
    budget: ComposerViewportBudget,
    dock_progress: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let active_spec = state.active_model_spec();
    let active_reasoning = state.active_reasoning_level();
    let (mode_icon, mode_label, is_elevated_mode) = match state.autonomy_mode {
        AutonomyMode::Plan => (Icon::Lock, "Plan", false),
        AutonomyMode::Supervised => (Icon::Shield, "Supervised", false),
        AutonomyMode::AutoWorkspace => (Icon::ShieldExclamationPoint, "Auto", true),
        AutonomyMode::Yolo => (Icon::ShieldExclamationPoint, "Yolo", true),
    };
    let checkout_label = state.checkout_label();
    let worktree_locked = state.is_worktree_locked();
    let branch_label = state.displayed_branch_label();
    let execution_dir = state.shown_name(state.execution_directory());
    let checkout_tooltip = if state.worktree_pending {
        "Creating isolated Git worktree…".to_string()
    } else if worktree_locked {
        format!("Session is bound to worktree {execution_dir} ({branch_label})")
    } else {
        "Choose a branch or a new worktree".to_string()
    };
    let ring_fill = app.context_ring_fill;
    let has_content = !state.composer_text.trim().is_empty() || !state.attached_files.is_empty();
    let can_send = state.can_submit_composer();

    let running = state.streaming;
    let waiting = state.queued_messages.len();
    let queue_note = (running && waiting > 0).then(|| match waiting {
        1 => "1 message waits for this turn.".to_string(),
        n => format!("{n} messages wait for this turn."),
    });

    let text_display = composer_text_display(state);

    let compact = state.appearance.density.is_compact();
    if state.attached_files.is_empty()
        && f32::from(app.composer_chips_scroll.offset().y).abs() > 0.5
    {
        app.composer_chips_scroll
            .set_offset(point(px(0.0), px(0.0)));
    }
    let show_send = !running || has_content;
    let stacked = state.composer_text.contains('\n') || !state.attached_files.is_empty();
    let left_controls_w = 36.0;
    let right_controls_w = if running && show_send { 70.0 } else { 36.0 };
    let geom = ComposerDockGeometry::compute(
        dock_progress,
        compact,
        stacked,
        left_controls_w,
        right_controls_w,
    );
    let trigger_bounds_slot = app.model_trigger_bounds.clone();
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
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_2()
        .when_some(state.provider_off_notice(), |column, notice| {
            column.child(
                div()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            // Takes the rest of the row; a wrapping row collapses it.
                            .flex_1()
                            .min_w_0()
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child(notice),
                    )
                    .child(
                        div()
                            .id("provider-off-settings")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(radius::TRIGGER))
                            .bg(ThemeTokens::color(tokens.surface_button_secondary))
                            .hover(|s| {
                                s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover))
                            })
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child("Open Settings")
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.open_settings(SettingsSection::Agents, cx);
                            })),
                    ),
            )
        })
        .map(|column| match render_account_picker(app, tokens, cx) {
            Some(picker) => column.child(picker),
            None => column,
        })
        .when_some(queue_note, |column, note| {
            column.child(
                div()
                    .id("queue-note")
                    .px_2()
                    .truncate()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(note),
            )
        })
        // Chat input box: eases smoothly from a ~120px centered launchpad composer
        // into a ~48px single-line docked pill while preserving the same stable editor.
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .px(px(geom.pad_x))
                .py(px(geom.pad_y))
                .rounded(px(geom.corner_radius))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.surface_composer))
                .shadow(vec![BoxShadow {
                    color: rgba(0x0000_0029).into(),
                    offset: point(px(0.0), px(6.0)),
                    blur_radius: px(20.0),
                    spread_radius: px(0.0),
                }])
                .when(!state.attached_files.is_empty(), |box_el| {
                    let mut chips = div()
                        .id("composer-attached-chips")
                        .w_full()
                        .min_w_0()
                        .max_h(px(budget.max_chips_h))
                        .overflow_y_scroll()
                        .track_scroll(&app.composer_chips_scroll)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5();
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
                                .max_w_full()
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
                                        .tooltip(text_tooltip("Remove attachment", tokens))
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            app.state.remove_attached_file(idx);
                                            cx.notify();
                                        })),
                                ),
                        );
                    }
                    box_el.child(chips)
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .min_h(px(geom.body_min_h))
                        .flex()
                        .flex_col()
                        .child({
                            let focused = state.key_target() == KeyTarget::Composer;
                            let is_empty = state.composer_text.is_empty();
                            let selection = app.composer_selected_range();
                            let input_content = if is_empty {
                                *app.composer_layout.borrow_mut() = None;
                                *app.composer_last_viewport.borrow_mut() = None;
                                if f32::from(app.composer_scroll.offset().y).abs() > 0.5 {
                                    app.composer_scroll.set_offset(point(px(0.0), px(0.0)));
                                }
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .pl(px(2.0))
                                    .flex()
                                    .items_center()
                                    .when(focused, |row| {
                                        row.child(caret_bar(app.caret_visible, 16.0, tokens))
                                    })
                                    .child(div().flex_1().min_w_0().pl(px(1.0)).child(text_display))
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
                                let layout = styled.layout().clone();
                                *app.composer_layout.borrow_mut() = Some(layout.clone());
                                let show_caret =
                                    focused && selection.is_none() && app.caret_visible;
                                let caret_idx =
                                    caret_index(&state.composer_text, state.composer_selection);
                                let caret_color = ThemeTokens::color(tokens.accent);
                                let reveal_caret = app.composer_reveal_caret;
                                let scroll = app.composer_scroll.clone();
                                let last_viewport = app.composer_last_viewport.clone();
                                let entity = cx.entity();
                                div()
                                    .relative()
                                    .w_full()
                                    .min_w_0()
                                    .pl(px(2.0))
                                    .child(styled)
                                    .child(
                                        canvas(
                                            |_bounds, _window, _cx| (),
                                            move |_bounds, (), window, cx| {
                                                let caret_pos =
                                                    layout.position_for_index(caret_idx);
                                                let line_h = layout.line_height();
                                                if show_caret && let Some(pos) = caret_pos {
                                                    window.paint_quad(quad(
                                                        Bounds::new(pos, size(px(1.5), line_h)),
                                                        Corners::default(),
                                                        caret_color,
                                                        Edges::default(),
                                                        gpui::transparent_black(),
                                                        gpui::BorderStyle::default(),
                                                    ));
                                                }

                                                let vp_bounds = scroll.bounds();
                                                let vp_w = f32::from(vp_bounds.size.width);
                                                let vp_h = f32::from(vp_bounds.size.height);
                                                if vp_h <= 0.0 {
                                                    if reveal_caret {
                                                        let entity = entity.clone();
                                                        cx.defer(move |cx| {
                                                            entity
                                                                .update(cx, |_app, cx| cx.notify());
                                                        });
                                                    }
                                                    return;
                                                }

                                                let current_offset = scroll.offset();
                                                let current_y = f32::from(current_offset.y);
                                                let max_offset_h =
                                                    f32::from(scroll.max_offset().height);
                                                let prev_snapshot = *last_viewport.borrow();
                                                let plan = plan_composer_scroll_on_layout(
                                                    prev_snapshot,
                                                    reveal_caret,
                                                    current_y,
                                                    max_offset_h,
                                                    f32::from(vp_bounds.origin.y),
                                                    vp_w,
                                                    vp_h,
                                                    caret_pos.map(|pos| {
                                                        (
                                                            f32::from(pos.y),
                                                            f32::from(line_h).max(16.0),
                                                        )
                                                    }),
                                                );
                                                *last_viewport.borrow_mut() =
                                                    Some(plan.next_snapshot);

                                                let needs_scroll =
                                                    (plan.target_y - current_y).abs() > 0.5;
                                                if needs_scroll || reveal_caret {
                                                    let entity = entity.clone();
                                                    let scroll = scroll.clone();
                                                    cx.defer(move |cx| {
                                                        entity.update(cx, |app, cx| {
                                                            app.composer_reveal_caret = false;
                                                            if needs_scroll {
                                                                scroll.set_offset(point(
                                                                    current_offset.x,
                                                                    px(plan.target_y),
                                                                ));
                                                                cx.notify();
                                                            }
                                                        });
                                                    });
                                                }
                                            },
                                        )
                                        .absolute()
                                        .inset_0()
                                        .size_full(),
                                    )
                                    .into_any_element()
                            };

                            div()
                                .w_full()
                                .min_w_0()
                                .pl(px(geom.input_pad_left))
                                .pr(px(geom.input_pad_right))
                                .pb(px(geom.input_pad_bottom))
                                .child(
                                    div()
                                        .id("composer-input")
                                        .cursor_text()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_y_scroll()
                                        .track_scroll(&app.composer_scroll)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                                                app.state.focus_composer();
                                                app.last_caret_activity = Instant::now();
                                                app.caret_visible = true;
                                                app.composer_reveal_caret = true;
                                                let len = app.state.composer_text.len();
                                                if len == 0 {
                                                    app.state.composer_selection = None;
                                                    app.composer_selecting = false;
                                                } else if ev.click_count >= 3 {
                                                    app.state.composer_selection = Some((0, len));
                                                    app.composer_selecting = false;
                                                } else {
                                                    let idx = app
                                                        .composer_index_for_position(ev.position);
                                                    if ev.click_count == 2 {
                                                        let (start, end) = word_bounds_at(
                                                            &app.state.composer_text,
                                                            idx,
                                                        );
                                                        app.state.composer_selection =
                                                            Some((start, end));
                                                        app.composer_selecting = false;
                                                    } else {
                                                        app.state.composer_selection =
                                                            Some((idx, idx));
                                                        app.composer_selecting = true;
                                                    }
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .min_h(px(if stacked { budget.min_editor_h } else { 28.0 }))
                                        .max_h(px(budget.max_editor_h))
                                        .text_size(px(font_size::COMPOSER))
                                        .text_color(ThemeTokens::color(if is_empty {
                                            tokens.text_secondary
                                        } else {
                                            tokens.text_primary
                                        }))
                                        .child(input_content),
                                )
                        })
                        .child(
                            div()
                                .id("attach-files-btn")
                                .absolute()
                                .left_0()
                                .bottom_0()
                                .cursor_pointer()
                                .flex_shrink_0()
                                .size(px(28.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(lucide_icon(Icon::Plus, 14.0, tokens.text_secondary))
                                .tooltip(text_tooltip("Attach files or images", tokens))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.open_attach_file_picker(cx);
                                })),
                        )
                        .child(
                            div()
                                .absolute()
                                .right_0()
                                .bottom_0()
                                .h(px(28.0))
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .when(show_send, |row| {
                                    row.child(
                                        div()
                                            .id("send-btn")
                                            .when(can_send, |el| el.cursor_pointer())
                                            .flex_shrink_0()
                                            .size(px(28.0))
                                            .rounded_full()
                                            .bg(ThemeTokens::color(if can_send {
                                                tokens.accent
                                            } else {
                                                tokens.send_disabled_bg
                                            }))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(lucide_icon(
                                                Icon::ArrowUp,
                                                14.0,
                                                if can_send {
                                                    tokens.surface_canvas
                                                } else {
                                                    tokens.send_disabled_fg
                                                },
                                            ))
                                            .tooltip(text_tooltip(
                                                match (
                                                    running,
                                                    state.settings.parsed_config.desktop.send_shortcut,
                                                ) {
                                                    (true, zeal_core::SendShortcut::Enter) => {
                                                        "Queue message for after this turn (Enter)"
                                                    }
                                                    (true, zeal_core::SendShortcut::CtrlEnter) => {
                                                        if cfg!(target_os = "macos") {
                                                            "Queue message for after this turn (Cmd+Enter)"
                                                        } else {
                                                            "Queue message for after this turn (Ctrl+Enter)"
                                                        }
                                                    }
                                                    (false, zeal_core::SendShortcut::Enter) => {
                                                        "Send message (Enter)"
                                                    }
                                                    (false, zeal_core::SendShortcut::CtrlEnter) => {
                                                        if cfg!(target_os = "macos") {
                                                            "Send message (Cmd+Enter)"
                                                        } else {
                                                            "Send message (Ctrl+Enter)"
                                                        }
                                                    }
                                                },
                                                tokens,
                                            ))
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                app.submit_composer(cx);
                                            })),
                                    )
                                })
                                .when(running, |row| {
                                    let is_cancelling = state.is_cancelling();
                                    row.child(
                                        div()
                                            .id("stop-turn-btn")
                                            .flex_shrink_0()
                                            .size(px(28.0))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(ThemeTokens::color(tokens.border_subtle))
                                            .bg(ThemeTokens::color(tokens.surface_subtle))
                                            .when(is_cancelling, |el| el.opacity(0.55))
                                            .when(!is_cancelling, |el| {
                                                el.cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(ThemeTokens::color(
                                                            tokens.surface_active_item,
                                                        ))
                                                    })
                                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                                        app.stop_turn(cx);
                                                    }))
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(lucide_icon(
                                                Icon::Square,
                                                12.0,
                                                if is_cancelling {
                                                    tokens.text_muted
                                                } else {
                                                    tokens.text_primary
                                                },
                                            ))
                                            .tooltip(text_tooltip(
                                                if is_cancelling {
                                                    "Stopping…"
                                                } else if waiting > 0 {
                                                    "Stop this turn and the waiting messages (Esc)"
                                                } else {
                                                    "Stop this turn (Esc)"
                                                },
                                                tokens,
                                            )),
                                    )
                                }),
                        ),
                ),
        )
        // Borderless inline metadata triggers directly below composer:
        // access + workspace on the left, model + context indicator on the right.
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x_2()
                .gap_y_1()
                .px_1()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .max_w_full()
                        // Borderless inline Autonomy / Workspace Trust trigger
                        .child(
                            div()
                                .id("autonomy-mode-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px_2()
                                .py_1()
                                .rounded(px(radius::TRIGGER))
                                .border_1()
                                .border_color(ThemeTokens::color(0x0000_0000))
                                .when(state.autonomy_menu_open, |el| {
                                    el.bg(ThemeTokens::color(tokens.surface_subtle))
                                })
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .focus(|s| {
                                    s.bg(ThemeTokens::color(tokens.surface_subtle))
                                        .border_color(ThemeTokens::color(tokens.border_focus))
                                })
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(px(font_size::TRIGGER))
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
                                .tooltip(text_tooltip(
                                    "Change autonomy mode & workspace trust",
                                    tokens,
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        let _ = app.state.dismiss_transient_activity();
                                        app.state.autonomy_menu_open =
                                            !app.state.autonomy_menu_open;
                                        if app.state.autonomy_menu_open {
                                            app.state.account_menu_open = false;
                                            app.dismiss_model_picker(false);
                                            app.state.slash_open = false;
                                            app.state.mention_suggestions.clear();
                                        }
                                        cx.notify();
                                    }),
                                ),
                        )
                        // Keep checkout and branch paired so narrow wrapping never strands
                        // the branch label alone or drops it below the viewport edge.
                        .child(
                            div()
                                .relative()
                                .flex()
                                .items_center()
                                .gap_1()
                                .min_w_0()
                                .max_w_full()
                                // The popover grows upward from the checkout button.
                                .when_some(state.branch_picker.as_ref(), |row, picker| {
                                    row.child(
                                        div().absolute().left_0().bottom(px(32.0)).child(deferred(
                                            anchored()
                                                .anchor(Corner::BottomLeft)
                                                .snap_to_window_with_margin(px(8.0))
                                                .child(render_branch_picker(
                                                    app, picker, tokens, cx,
                                                )),
                                        )),
                                    )
                                })
                                .child(
                                    div()
                                        .id("toggle-checkout")
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(radius::TRIGGER))
                                        .border_1()
                                        .border_color(ThemeTokens::color(0x0000_0000))
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .focus(|s| {
                                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                        })
                                        .when(!state.worktree_pending, |el| {
                                            el.cursor_pointer()
                                                .hover(|s| {
                                                    s.bg(ThemeTokens::color(tokens.surface_subtle))
                                                })
                                                .focus(|s| {
                                                    s.bg(ThemeTokens::color(tokens.surface_subtle))
                                                        .border_color(ThemeTokens::color(
                                                            tokens.border_focus,
                                                        ))
                                                })
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|_app, _ev, _w, cx| {
                                                        cx.stop_propagation();
                                                    }),
                                                )
                                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                                    app.toggle_branch_picker(cx);
                                                }))
                                        })
                                        .when(worktree_locked && !state.worktree_pending, |el| {
                                            el.child(lucide_icon(
                                                Icon::Lock,
                                                11.0,
                                                tokens.text_secondary,
                                            ))
                                        })
                                        .child(checkout_label)
                                        .when(state.branch_picker.is_none(), |el| {
                                            el.tooltip(text_tooltip(checkout_tooltip, tokens))
                                        }),
                                )
                                .child(
                                    div()
                                        .id("composer-branch")
                                        .min_w_0()
                                        .max_w(px(COMPOSER_BRANCH_MAX_W_PX))
                                        .px_1p5()
                                        .py_1()
                                        .rounded(px(radius::TRIGGER))
                                        .border_1()
                                        .border_color(ThemeTokens::color(0x0000_0000))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                        .focus(|s| {
                                            s.bg(ThemeTokens::color(tokens.surface_subtle))
                                                .border_color(ThemeTokens::color(
                                                    tokens.border_focus,
                                                ))
                                        })
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_muted))
                                        .tooltip(text_tooltip(
                                            format_branch_tooltip(&execution_dir, &branch_label),
                                            tokens,
                                        ))
                                        .child(lucide_icon(
                                            Icon::GitBranch,
                                            12.5,
                                            tokens.text_muted,
                                        ))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .child(sanitize_single_line(&branch_label)),
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .max_w_full()
                        .flex_shrink_0()
                        .child({
                            let inline_reasoning =
                                active_reasoning.filter(|&lvl| lvl != ReasoningLevel::Off);
                            let trigger = state.model_trigger();
                            let model_tooltip = format!(
                                "{}\n{}",
                                format_model_selector_tooltip(&trigger.name, active_reasoning),
                                sanitize_single_line(&trigger.tooltip),
                            );
                            div()
                                .id("model-selector-btn")
                                .relative()
                                .cursor_pointer()
                                .min_w_0()
                                .max_w(px(COMPOSER_MODEL_MAX_W_PX))
                                .px_2()
                                .py_1()
                                .rounded(px(radius::TRIGGER))
                                .border_1()
                                .border_color(ThemeTokens::color(0x0000_0000))
                                .when(state.model_menu_open, |el| {
                                    el.bg(ThemeTokens::color(tokens.surface_subtle))
                                })
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .focus(|s| {
                                    s.bg(ThemeTokens::color(tokens.surface_subtle))
                                        .border_color(ThemeTokens::color(tokens.border_focus))
                                })
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(if state.model_menu_open {
                                    tokens.text_primary
                                } else {
                                    tokens.text_secondary
                                }))
                                .child(
                                    div().absolute().inset_0().child(
                                        canvas(
                                            move |bounds, _window, _cx| {
                                                *trigger_bounds_slot.borrow_mut() = Some(bounds);
                                            },
                                            |_bounds, _, _window, _cx| {},
                                        )
                                        .size_full(),
                                    ),
                                )
                                .child(provider_logo(
                                    active_spec.provider,
                                    13.0,
                                    tokens.text_secondary,
                                ))
                                .child({
                                    let trigger = state.model_trigger();
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .min_w_0()
                                        .max_w(px(220.0))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w(px(160.0))
                                                .min_w_0()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(sanitize_single_line(&trigger.name)),
                                        )
                                        .when_some(trigger.note, |row, note| {
                                            row.child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(font_size::TRIGGER))
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_muted,
                                                    ))
                                                    .child(sanitize_single_line(&note)),
                                            )
                                        })
                                })
                                .when_some(inline_reasoning, |btn, lvl| {
                                    btn.child(
                                        div()
                                            .flex_shrink_0()
                                            .pl_0p5()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(lvl.tick_label()),
                                    )
                                })
                                .tooltip(text_tooltip(model_tooltip, tokens))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        if app.state.model_menu_open {
                                            app.dismiss_model_picker(false);
                                        } else {
                                            app.open_model_picker(super::ModelPickerOrigin::Main);
                                        }
                                        cx.notify();
                                    }),
                                )
                        })
                        // Dynamic animated circular context-window ring
                        .child(render_context_ring(app, ring_fill, tokens, cx)),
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
        .when(state.model_menu_open, |el| {
            el.child(render_model_popover_anchored(app, false, true, tokens, cx))
        })
        .when(state.autonomy_menu_open, |el| {
            el.child(render_autonomy_popover(app, tokens, cx))
        })
}

/// The chat's CLI account, and the menu that moves the chat to another one.
fn render_account_picker(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<gpui::Div> {
    let state = &app.state;
    let choices = state.account_choices();
    let label = state.account_label();
    if choices.is_empty() && label.is_none() {
        return None;
    }
    let missing = state.account_missing();
    let mut label = format!(
        "Account: {}",
        label.unwrap_or_else(|| "Default".to_string())
    );
    if missing {
        label.push_str(" (not set up)");
    }
    let secondary = ThemeTokens::color(tokens.text_secondary);
    let trigger = div()
        .id("account-note")
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .cursor_pointer()
        .max_w_full()
        .px_2()
        .rounded(px(radius::TRIGGER))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
        .truncate()
        .text_xs()
        .text_color(if missing {
            ThemeTokens::color(tokens.warning)
        } else {
            secondary
        })
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| cx.stop_propagation()),
        )
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.state.account_menu_open = !app.state.account_menu_open;
            app.state.autonomy_menu_open = false;
            app.dismiss_model_picker(false);
            cx.notify();
        }));
    let row = div().relative().flex().min_w_0().child(trigger);
    if !state.account_menu_open || choices.is_empty() {
        return Some(row);
    }

    let mut menu = div()
        .id("account-menu")
        .occlude()
        .w(px(256.0))
        .p_1()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_md()
        .flex()
        .flex_col()
        .gap_0p5()
        .text_size(px(font_size::TRIGGER))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| cx.stop_propagation()),
        );
    for (idx, (dir, name, current)) in choices.into_iter().enumerate() {
        menu = menu.child(
            div()
                .id(("account-option", idx))
                .tab_index(0)
                .focus(super::provider_login::focus_style(tokens))
                .when(!state.streaming, |el| el.cursor_pointer())
                .when(state.streaming, |el| el.opacity(0.55))
                .px_2()
                .py_1()
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(sanitize_single_line(&name)),
                )
                .when(current, |el| {
                    el.child(lucide_icon(Icon::Check, 12.0, tokens.text_primary))
                })
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.account_menu_open = false;
                    if let Some(cmd) = app.state.switch_account_command(dir.clone()) {
                        app.send(cmd);
                    }
                    cx.notify();
                })),
        );
    }
    let note = if state.streaming {
        "Stop the reply before switching accounts."
    } else {
        "Switching continues this chat on the other account with a summary. The current account's session stays in its folder."
    };
    menu = menu
        .child(div().px_2().py_1().text_color(secondary).child(note))
        .child(
            div()
                .id("account-manage")
                .tab_index(0)
                .focus(super::provider_login::focus_style(tokens))
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .text_color(secondary)
                .child("Manage accounts in Settings")
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.account_menu_open = false;
                    app.open_settings(SettingsSection::Models, cx);
                })),
        );
    Some(
        row.child(
            div().absolute().left_0().bottom(px(20.0)).child(
                deferred(
                    anchored()
                        .anchor(Corner::BottomLeft)
                        .snap_to_window_with_margin(px(8.0))
                        .child(menu),
                )
                .with_priority(2),
            ),
        ),
    )
}

pub(crate) const MODEL_POPOVER_WIDTH_PX: f32 = 296.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ModelPopoverPlacement {
    pub open_downward: bool,
    pub max_popover_h: f32,
}

/// Above-first popover placement clamped to the viewport for both composer shapes.
///
/// Opens upward whenever there is enough room above the trigger (`>= 160px`) or at
/// least as much room above as below; flips downward only when cramped near the top.
pub(crate) fn resolve_model_popover_placement(
    viewport_h: f32,
    trigger_y_bounds: Option<(f32, f32)>,
) -> ModelPopoverPlacement {
    const WINDOW_MARGIN_H: f32 = 16.0;
    const TRIGGER_GAP_PX: f32 = 8.0;
    const MIN_POPOVER_H: f32 = 160.0;
    const DEFAULT_POPOVER_H: f32 = 552.0;

    let full_h = if viewport_h.is_finite() && viewport_h > 0.0 {
        (viewport_h - WINDOW_MARGIN_H).max(MIN_POPOVER_H)
    } else {
        DEFAULT_POPOVER_H
    };
    let Some((trigger_top, trigger_bottom)) = trigger_y_bounds else {
        return ModelPopoverPlacement {
            open_downward: false,
            max_popover_h: full_h,
        };
    };
    if !viewport_h.is_finite()
        || viewport_h <= 0.0
        || !trigger_top.is_finite()
        || !trigger_bottom.is_finite()
    {
        return ModelPopoverPlacement {
            open_downward: false,
            max_popover_h: full_h,
        };
    }
    let space_above = (trigger_top - TRIGGER_GAP_PX - TRIGGER_GAP_PX).max(0.0);
    let space_below = (viewport_h - trigger_bottom - TRIGGER_GAP_PX - TRIGGER_GAP_PX).max(0.0);
    let open_downward = space_above < MIN_POPOVER_H && space_below > space_above;
    let available_h = if open_downward {
        space_below
    } else {
        space_above
    };
    ModelPopoverPlacement {
        open_downward,
        max_popover_h: available_h.max(MIN_POPOVER_H).min(full_h),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ModelPopoverBudget {
    pub max_popover_h: f32,
    pub max_list_h: f32,
}

/// Bounds the model selector popover and its scrollable model list to the
/// available height so fixed search and reasoning controls stay visible even
/// with long search results, status notices, and a short window.
pub(crate) fn compute_model_popover_budget(
    available_h: f32,
    has_slider: bool,
    notice_blocks: usize,
) -> ModelPopoverBudget {
    const WINDOW_MARGIN_H: f32 = 16.0;
    const MIN_POPOVER_H: f32 = 160.0;
    const DEFAULT_POPOVER_H: f32 = 552.0;
    const SEARCH_BAR_H: f32 = 38.0;
    const SLIDER_FOOTER_H: f32 = 78.0;
    const EMPTY_FOOTER_H: f32 = 8.0;
    const NOTICE_BLOCK_H: f32 = 48.0;
    const MIN_LIST_H: f32 = 56.0;
    const DEFAULT_LIST_H: f32 = 204.0;

    let max_popover_h = if available_h.is_finite() && available_h > 0.0 {
        (available_h - WINDOW_MARGIN_H).max(MIN_POPOVER_H)
    } else {
        DEFAULT_POPOVER_H
    };
    let footer_h = if has_slider {
        SLIDER_FOOTER_H
    } else {
        EMPTY_FOOTER_H
    };
    let notices_h = (notice_blocks as f32) * NOTICE_BLOCK_H;
    let max_list_h = (max_popover_h - SEARCH_BAR_H - footer_h - notices_h)
        .clamp(MIN_LIST_H, DEFAULT_LIST_H)
        .floor();
    ModelPopoverBudget {
        max_popover_h,
        max_list_h,
    }
}

pub(crate) fn render_model_popover_anchored(
    app: &ZealGuiApp,
    _open_downward: bool,
    align_right: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let reduced_motion = state.appearance.reduced_motion;
    let dur = if reduced_motion {
        std::time::Duration::from_millis(1)
    } else {
        MODEL_POPUP_DURATION
    };
    let all_groups = app.picker_groups();
    let has_usable_connections = !all_groups.is_empty();
    let search_query = state.model_search_query.trim();
    let visible_groups = if !has_usable_connections {
        Vec::new()
    } else if search_query.is_empty() {
        all_groups
    } else {
        filter_provider_groups(&all_groups, search_query)
    };
    let active_spec = app.picker_spec();
    let active_reasoning = app.picker_reasoning();
    let display_reasoning = app.reasoning_drag_preview_level.or(active_reasoning);
    let streaming = app.picker_locked();
    let catalog_notices = if has_usable_connections {
        app.state.catalog_notices()
    } else {
        Vec::new()
    };
    let has_status_notice = app.model_picker_notice.is_some() || streaming;
    let notice_blocks = usize::from(!catalog_notices.is_empty()) + usize::from(has_status_notice);
    let trigger_y = if app.side_model_menu_tab.is_some() {
        app.side_model_trigger_bounds.borrow().map(|b| {
            let top = f32::from(b.origin.y);
            (top, top + f32::from(b.size.height))
        })
    } else {
        app.model_trigger_bounds.borrow().map(|b| {
            let top = f32::from(b.origin.y);
            (top, top + f32::from(b.size.height))
        })
    };
    let placement = resolve_model_popover_placement(app.last_viewport_height, trigger_y);
    let open_downward = placement.open_downward;
    let has_slider = has_usable_connections && active_spec.supported_reasoning.len() >= 2;
    let popover_budget =
        compute_model_popover_budget(placement.max_popover_h + 16.0, has_slider, notice_blocks);
    let popover_bg = tokens.popover_bg();
    let search_focused =
        state.key_target() == KeyTarget::ModelSearch || app.side_model_menu_tab.is_some();
    let total_visible_rows: usize = visible_groups.iter().map(|g| g.models.len()).sum();
    let focused_row_idx = super::clamp_picker_index(app.model_picker_selected, total_visible_rows);

    // Pinned top search input in a soft borderless pill
    let search_bar = div()
        .w_full()
        .flex_shrink_0()
        .px_1p5()
        .pt_1p5()
        .pb_0p5()
        .child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .rounded(px(radius::CONTROL))
                .bg(ThemeTokens::color(tokens.surface_input_subtle))
                .flex()
                .items_center()
                .gap_1p5()
                .child(lucide_icon(Icon::Search, 12.0, tokens.text_muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(if state.model_search_query.is_empty() {
                            tokens.text_secondary
                        } else {
                            tokens.text_primary
                        }))
                        .when(
                            search_focused && state.model_search_query.is_empty(),
                            |row| row.child(caret_bar(app.caret_visible, 12.5, tokens)),
                        )
                        .child(div().min_w_0().truncate().child(
                            if state.model_search_query.is_empty() {
                                "Search models…".to_string()
                            } else {
                                sanitize_single_line(&state.model_search_query)
                            },
                        ))
                        .when(
                            search_focused && !state.model_search_query.is_empty(),
                            |row| row.child(caret_bar(app.caret_visible, 12.5, tokens)),
                        ),
                )
                .when(!state.model_search_query.is_empty(), |bar| {
                    bar.child(
                        div()
                            .id("model-search-clear")
                            .cursor_pointer()
                            .p_0p5()
                            .rounded_full()
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.state.model_search_query.clear();
                                app.model_picker_selected = 0;
                                app.model_picker_notice = None;
                                app.model_list_scroll.set_offset(point(px(0.0), px(0.0)));
                                cx.notify();
                            })),
                    )
                }),
        );

    // Single-column grouped model list bounded by available height so search & reasoning stay fixed
    let mut model_list = div()
        .id("model-selector-list")
        .track_scroll(&app.model_list_scroll)
        .w_full()
        .min_h_0()
        .max_h(px(popover_budget.max_list_h))
        .overflow_y_scroll()
        .px_1p5()
        .py_0p5()
        .flex()
        .flex_col()
        .gap(px(1.0));

    if !has_usable_connections {
        model_list = model_list.child(
            div()
                .py_5()
                .px_3()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("No usable connections"),
                )
                .child(
                    div()
                        .id("open-providers-empty-btn")
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(tokens.surface_button_secondary))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Open Providers")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.dismiss_model_picker(false);
                            app.open_settings(SettingsSection::Models, cx);
                        })),
                ),
        );
    } else if visible_groups.is_empty() {
        model_list = model_list.child(
            div()
                .py_4()
                .px_2p5()
                .flex()
                .flex_col()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("No models found"),
                )
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("For an API model, type its full ID, like openai/model-id."),
                )
                .child(
                    div()
                        .id("clear-model-search-btn")
                        .cursor_pointer()
                        .mt_1()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(tokens.surface_button_secondary))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Clear search")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.state.model_search_query.clear();
                            app.model_picker_selected = 0;
                            app.model_picker_notice = None;
                            app.model_list_scroll.set_offset(point(px(0.0), px(0.0)));
                            cx.notify();
                        })),
                ),
        );
    } else {
        let mut row_uid = 0usize;
        let mut emitted_cli_header = false;
        let mut emitted_any_header = false;
        for group in &visible_groups {
            let is_cli = group.brand.is_cli();
            if is_cli {
                if !emitted_cli_header {
                    model_list = model_list.child(
                        div()
                            .px_2()
                            .pt(px(if !emitted_any_header { 2.0 } else { 7.0 }))
                            .pb_0p5()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .child("CLI"),
                            ),
                    );
                    emitted_cli_header = true;
                    emitted_any_header = true;
                }
            } else {
                model_list = model_list.child(
                    div()
                        .px_2()
                        .pt(px(if !emitted_any_header { 2.0 } else { 7.0 }))
                        .pb_0p5()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(provider_logo(group.brand, 10.5, tokens.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(format!(
                                    "{} · {}",
                                    group.brand.label(),
                                    group.brand.connection_label()
                                )),
                        )
                        .when_some(state.group_note(group.brand), |header, note| {
                            header.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.0))
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .child(note),
                            )
                        }),
                );
                emitted_any_header = true;
            }

            for spec in &group.models {
                let selected = spec.backend == active_spec.backend
                    && spec.id == active_spec.id
                    && spec.acp_agent == active_spec.acp_agent;
                let spec_for_click = spec.clone();
                let ctx_label = spec.context_window_label();
                let id_idx = row_uid;
                row_uid += 1;
                let is_focused_row = !streaming && id_idx == focused_row_idx;

                model_list = model_list.child(
                    div()
                        .id(("model-opt", id_idx))
                        .when(!streaming, |el| el.cursor_pointer())
                        .when(streaming, |el| el.opacity(0.55))
                        .h(px(28.0))
                        .flex_shrink_0()
                        .px_2()
                        .rounded(px(radius::ROW))
                        .when(selected, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_active_item))
                        })
                        .when(!selected && is_focused_row, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .when(!streaming && !selected, |el| {
                            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.select_model_spec(&spec_for_click, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .when(is_cli, |row| {
                                    row.child(provider_logo(
                                        spec.provider,
                                        12.0,
                                        tokens.text_secondary,
                                    ))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(font_size::TRIGGER))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .truncate()
                                        .child(sanitize_single_line(&spec.display_name)),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .when_some(spec.tag, |el, tag| {
                                    el.child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(tag),
                                    )
                                })
                                .when(!ctx_label.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(ctx_label),
                                    )
                                })
                                .when(selected, |right| {
                                    right.child(lucide_icon(Icon::Check, 12.0, tokens.text_primary))
                                }),
                        ),
                );
            }
        }
    }

    let effort_footer = if has_slider {
        render_thermal_matrix_slider(app, &active_spec, display_reasoning, tokens, cx)
    } else {
        div().flex_shrink_0().pb_1p5().into_any_element()
    };

    let popover = div()
        .id("model-selector-popover")
        .occlude()
        .w(px(MODEL_POPOVER_WIDTH_PX))
        .max_h(px(popover_budget.max_popover_h))
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(popover_bg))
        .shadow(vec![BoxShadow {
            color: rgba(0x0000_0052).into(),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(0.0),
        }])
        .overflow_hidden()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                cx.stop_propagation();
            }),
        )
        // Handle drag moves and release directly on the occluded popover so
        // `.occlude()` never blocks slider dragging inside the popup.
        .on_mouse_move(cx.listener(|app, ev: &MouseMoveEvent, _w, cx| {
            if app.reasoning_dragging {
                if !ev.dragging() {
                    app.finish_reasoning_drag(cx);
                } else {
                    app.update_reasoning_drag(ev.position.x, cx);
                }
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|app, _ev, _w, cx| {
                if app.reasoning_dragging {
                    app.finish_reasoning_drag(cx);
                }
            }),
        )
        .flex()
        .flex_col()
        .child(search_bar)
        .child(model_list)
        .when(!catalog_notices.is_empty(), |card| {
            let notices = catalog_notices;
            let checking = app.checking_providers;
            card.child(
                div()
                    .flex_shrink_0()
                    .mx_2()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .children(notices.into_iter().map(|notice| {
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .child(notice)
                            })),
                    )
                    .child(
                        div()
                            .id("refresh-models-btn")
                            .flex_shrink_0()
                            .when(!checking, |btn| btn.cursor_pointer())
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(radius::TRIGGER))
                            .bg(ThemeTokens::color(tokens.surface_button_secondary))
                            .when(!checking, |btn| {
                                btn.hover(|s| {
                                    s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover))
                                })
                            })
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(if checking {
                                tokens.text_muted
                            } else {
                                tokens.text_primary
                            }))
                            .child(if checking {
                                super::Loading::inline(
                                    "Checking…",
                                    tokens,
                                    app.state.appearance.reduced_motion,
                                )
                                .key("refresh-models-btn")
                                .immediate_label()
                                .text_size(10.5)
                                .color_secondary(tokens.text_muted)
                                .into_any_element()
                            } else {
                                "Refresh".into_any_element()
                            })
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                if !app.checking_providers {
                                    app.check_agents();
                                    cx.notify();
                                }
                            })),
                    ),
            )
        })
        .when_some(app.model_picker_notice.clone(), |card, notice| {
            card.child(
                div()
                    .flex_shrink_0()
                    .mx_2()
                    .mb_1()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(10.5))
                    .text_color(ThemeTokens::color(tokens.warning))
                    .child(app.state.shown(&sanitize_single_line(&notice))),
            )
        })
        .when(streaming && app.model_picker_notice.is_none(), |card| {
            card.child(
                div()
                    .flex_shrink_0()
                    .mx_2()
                    .mb_1()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(10.5))
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child("Wait for current turn to finish"),
            )
        })
        .child(effort_footer)
        .with_animation(
            "model-popover-enter",
            Animation::new(dur).with_easing(ease_out_cubic),
            move |el, delta| {
                if open_downward {
                    el.opacity(delta).mt(px(delta * 6.0))
                } else {
                    el.opacity(delta).mb(px(delta * 6.0))
                }
            },
        );
    // Anchor inside the window in a deferred overlay layer so neither launchpad
    // nor docked mode clips the reasoning footer in short windows.
    let anchor = if open_downward {
        div().absolute().top_full()
    } else {
        div().absolute().bottom(px(36.0))
    };
    let anchor = if align_right {
        anchor.right(px(0.0))
    } else {
        anchor.left(px(0.0))
    };
    let corner = match (open_downward, align_right) {
        (true, true) => Corner::TopRight,
        (true, false) => Corner::TopLeft,
        (false, true) => Corner::BottomRight,
        (false, false) => Corner::BottomLeft,
    };
    anchor
        .child(
            deferred(
                anchored()
                    .anchor(corner)
                    .snap_to_window_with_margin(px(8.0))
                    .child(popover),
            )
            .with_priority(2),
        )
        .into_any_element()
}

/// Zeal's compact OLED Compute-Core Dot-Matrix reasoning slider:
/// single-line header, sleek 20px recessed groove filled with a 3-row glowing
/// micro-cell matrix that densifies and heats up from left to right, subtle
/// stop detents, high-contrast framed thumb with a center notch, and compact
/// clickable stop labels below.
fn render_thermal_matrix_slider(
    app: &ZealGuiApp,
    active_spec: &crate::models::ModelSpec,
    display_level: Option<ReasoningLevel>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let stops = &active_spec.supported_reasoning;
    let theme_mode = app.state.theme_mode;
    let streaming = app.picker_locked();

    // Nothing to choose, so no control. The padding keeps the list off the edge.
    if stops.len() < 2 {
        return div().flex_shrink_0().pb_1p5().into_any_element();
    }

    let thumb_frac = app.reasoning_thumb_fraction.clamp(0.0, 1.0);
    let live_color = if display_level.is_some() {
        thermal_color_at_fraction(stops, thumb_frac, theme_mode, tokens)
    } else {
        tokens.text_muted
    };
    let (header_label, label_color, intensity) = match display_level {
        Some(active_lvl) => {
            let color = if active_lvl == ReasoningLevel::Off {
                tokens.text_primary
            } else {
                thermal_text_color(active_lvl, theme_mode, tokens)
            };
            (active_lvl.label(), color, active_lvl.thermal_intensity())
        }
        None => ("Default", tokens.text_secondary, 0.0),
    };
    let wave_phase = app.reasoning_wave_phase;
    let hover_stop = if app.reasoning_dragging {
        None
    } else {
        app.reasoning_hover_stop
    };
    let thumb_expanded = app.reasoning_dragging || hover_stop.is_some();
    let stops_for_canvas = stops.to_vec();
    let bounds_slot = app.reasoning_slider_bounds.clone();
    let tokens_copy = *tokens;
    let groove_bg = match theme_mode {
        crate::theme::ThemeMode::Dark => tokens.bg_canvas,
        crate::theme::ThemeMode::Light => tokens.bg_pill,
    };
    let thumb_fill = match theme_mode {
        crate::theme::ThemeMode::Dark => 0xECEEF2FF,
        crate::theme::ThemeMode::Light => 0xFFFFFFFF,
    };
    let thumb_notch = match theme_mode {
        crate::theme::ThemeMode::Dark => 0x16181DFF,
        crate::theme::ThemeMode::Light => 0x1F232BFF,
    };

    // Compact clickable stop labels tucked under the groove
    let mut stop_labels = div().w_full().flex().items_center().justify_between();
    for (idx, &stop) in stops.iter().enumerate() {
        let is_active = display_level == Some(stop);
        let is_hovered = hover_stop == Some(idx);
        let stop_col = if is_active {
            label_color
        } else if is_hovered {
            tokens.text_primary
        } else {
            tokens.text_muted
        };
        stop_labels = stop_labels.child(
            div()
                .id(("reasoning-stop-lbl", idx))
                .when(!streaming, |el| el.cursor_pointer())
                .px_0p5()
                .text_size(px(9.5))
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(ThemeTokens::color(stop_col))
                .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.commit_reasoning_level(Some(stop), cx);
                }))
                .child(stop.tick_label()),
        );
    }

    div()
        .w_full()
        .flex_shrink_0()
        .px(px(14.0))
        .pt(px(10.0))
        .pb(px(12.0))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .when(streaming, |el| el.opacity(0.55))
        .flex()
        .flex_col()
        .gap_1p5()
        // Compact single-line header: REASONING on left, active level on right
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("REASONING"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(label_color))
                        .child(header_label),
                ),
        )
        // Compact 20px Recessed OLED Compute-Core Dot-Matrix Groove
        .child(
            div()
                .id("reasoning-matrix-track")
                .when(!streaming, |el| el.cursor_pointer())
                .w_full()
                .h(px(22.0))
                .on_hover(cx.listener(|app, hovered: &bool, _w, cx| {
                    if !*hovered && app.reasoning_hover_stop.take().is_some() {
                        cx.notify();
                    }
                }))
                .on_mouse_move(cx.listener(|app, ev: &MouseMoveEvent, _w, cx| {
                    if app.picker_locked() || app.reasoning_dragging {
                        return;
                    }
                    let spec = app.picker_spec();
                    if spec.supported_reasoning.len() < 2 {
                        return;
                    }
                    if let Some(bounds) = *app.reasoning_slider_bounds.borrow() {
                        let frac = slider_fraction_from_x(
                            f32::from(ev.position.x),
                            f32::from(bounds.origin.x),
                            f32::from(bounds.size.width),
                            8.0,
                        );
                        let idx = nearest_stop_index(frac, spec.supported_reasoning.len());
                        if app.reasoning_hover_stop != Some(idx) {
                            app.reasoning_hover_stop = Some(idx);
                            cx.notify();
                        }
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        if app.picker_locked() {
                            return;
                        }
                        let spec = app.picker_spec();
                        if spec.supported_reasoning.len() < 2 {
                            return;
                        }
                        if let Some(bounds) = *app.reasoning_slider_bounds.borrow() {
                            let frac = slider_fraction_from_x(
                                f32::from(ev.position.x),
                                f32::from(bounds.origin.x),
                                f32::from(bounds.size.width),
                                8.0,
                            );
                            let idx = nearest_stop_index(frac, spec.supported_reasoning.len());
                            app.reasoning_dragging = true;
                            app.reasoning_drag_fraction = Some(frac);
                            app.reasoning_drag_preview_level =
                                spec.supported_reasoning.get(idx).copied();
                            app.reasoning_thumb_fraction = frac;
                            cx.notify();
                        }
                    }),
                )
                .child(
                    canvas(
                        move |bounds, _window, _cx| {
                            *bounds_slot.borrow_mut() = Some(bounds);
                        },
                        move |bounds: Bounds<Pixels>, _, window, _cx| {
                            const GROOVE_H: f32 = 20.0;
                            const GROOVE_R: f32 = 6.0;
                            const INSET: f32 = 2.0;
                            const RAIL_PAD: f32 = 8.0;
                            const CELL_SZ: f32 = 2.5;
                            const CELL_PITCH: f32 = 4.0;
                            const ROWS: usize = 3;

                            let thumb_w: f32 = if thumb_expanded { 13.0 } else { 11.5 };
                            let thumb_h: f32 = if thumb_expanded { 20.0 } else { 18.0 };

                            let left = f32::from(bounds.origin.x);
                            let width = f32::from(bounds.size.width).max(28.0);
                            let cy =
                                f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                            let groove_top = cy - GROOVE_H * 0.5;

                            let rail_left = left + RAIL_PAD;
                            let rail_w = (width - 2.0 * RAIL_PAD).max(1.0);
                            let thumb_cx = rail_left + rail_w * thumb_frac;

                            // 1. Recessed dark groove housing
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(left), px(groove_top)),
                                    size(px(width), px(GROOVE_H)),
                                ),
                                Corners::all(px(GROOVE_R)),
                                ThemeTokens::color(groove_bg),
                                Edges::all(px(1.0)),
                                ThemeTokens::color(tokens_copy.border_hairline),
                                gpui::BorderStyle::Solid,
                            ));

                            // 2. Active subtle thermal wash up to the thumb (no inner outline)
                            let inner_left = left + INSET;
                            let fill_w = (thumb_cx - inner_left).max(0.0);
                            let inner_h = GROOVE_H - 2.0 * INSET;
                            if fill_w > 3.0 {
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(inner_left), px(groove_top + INSET)),
                                        size(px(fill_w), px(inner_h)),
                                    ),
                                    Corners::all(px(GROOVE_R - 2.0)),
                                    ThemeTokens::color(with_packed_alpha(
                                        live_color,
                                        if intensity <= 0.05 { 0.04 } else { 0.11 },
                                    )),
                                    Edges::default(),
                                    ThemeTokens::color(0x0000_0000),
                                    gpui::BorderStyle::Solid,
                                ));
                            }

                            // 3. 3-row OLED compute-core micro-cell dot-matrix inside active fill
                            let grid_start = inner_left + 3.0;
                            let grid_end = (thumb_cx - thumb_w * 0.5 - 1.5).max(grid_start);
                            let grid_h = (ROWS as f32 - 1.0) * CELL_PITCH + CELL_SZ;
                            let grid_top = cy - grid_h * 0.5;
                            let mut cx_cell = grid_start;
                            let mut col = 0usize;
                            while cx_cell + CELL_SZ <= grid_end {
                                let col_u = ((cx_cell - rail_left) / rail_w).clamp(0.0, 1.0);
                                let cell_col = thermal_color_at_fraction(
                                    &stops_for_canvas,
                                    col_u,
                                    theme_mode,
                                    &tokens_copy,
                                );
                                for row in 0..ROWS {
                                    let alpha =
                                        thermal_matrix_cell(col, row, col_u, intensity, wave_phase);
                                    if alpha <= 0.01 {
                                        continue;
                                    }
                                    let ry = grid_top + (row as f32) * CELL_PITCH;
                                    window.paint_quad(quad(
                                        Bounds::new(
                                            point(px(cx_cell), px(ry)),
                                            size(px(CELL_SZ), px(CELL_SZ)),
                                        ),
                                        Corners::all(px(0.8)),
                                        ThemeTokens::color(with_packed_alpha(cell_col, alpha)),
                                        Edges::default(),
                                        ThemeTokens::color(0x0000_0000),
                                        gpui::BorderStyle::Solid,
                                    ));
                                }
                                cx_cell += CELL_PITCH;
                                col += 1;
                            }

                            // 4. Recessed stop notches along the rail
                            for i in 1..stops_for_canvas.len().saturating_sub(1) {
                                let sf = stop_fraction(i, stops_for_canvas.len());
                                let tx = rail_left + rail_w * sf;
                                if (tx - thumb_cx).abs() < thumb_w * 0.65 {
                                    continue;
                                }
                                let covered = tx < thumb_cx;
                                let tick_col = if covered {
                                    with_packed_alpha(tokens_copy.text_primary, 0.25)
                                } else {
                                    with_packed_alpha(tokens_copy.text_muted, 0.42)
                                };
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(tx - 0.75), px(cy - 2.5)),
                                        size(px(1.5), px(5.0)),
                                    ),
                                    Corners::all(px(0.75)),
                                    ThemeTokens::color(tick_col),
                                    Edges::default(),
                                    ThemeTokens::color(0x0000_0000),
                                    gpui::BorderStyle::Solid,
                                ));
                            }

                            // 5. Crisp compact framed thumb (thermal bezel + bright tactile cap + dark notch)
                            let tx = thumb_cx - thumb_w * 0.5;
                            let ty = cy - thumb_h * 0.5;
                            window.paint_quad(quad(
                                Bounds::new(point(px(tx), px(ty)), size(px(thumb_w), px(thumb_h))),
                                Corners::all(px(4.5)),
                                ThemeTokens::color(live_color),
                                Edges::default(),
                                ThemeTokens::color(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(tx + 1.5), px(ty + 1.5)),
                                    size(px(thumb_w - 3.0), px(thumb_h - 3.0)),
                                ),
                                Corners::all(px(3.0)),
                                ThemeTokens::color(thumb_fill),
                                Edges::default(),
                                ThemeTokens::color(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(thumb_cx - 0.75), px(cy - 3.5)),
                                    size(px(1.5), px(7.0)),
                                ),
                                Corners::all(px(0.75)),
                                ThemeTokens::color(thumb_notch),
                                Edges::default(),
                                ThemeTokens::color(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                        },
                    )
                    .size_full(),
                ),
        )
        .child(stop_labels)
        .into_any_element()
}

/// Renders a dynamic circular progress ring for the token context window with
/// hover/focus highlight and a compact Zeron-style breakdown popover anchored above.
fn render_context_ring(
    app: &ZealGuiApp,
    fill_fraction: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let breakdown = state.context_breakdown();
    let clamped = if breakdown.capacity_tokens.is_some() {
        fill_fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let hovered = state.context_ring.hovered;
    let focused = state.context_ring.focused;
    let active = hovered || focused;
    let popover_open = state.context_ring_popover_open();

    let track_color = ThemeTokens::color(if active {
        lerp_packed_rgba(tokens.bg_pill, tokens.text_secondary, 0.52)
    } else {
        lerp_packed_rgba(tokens.bg_pill, tokens.text_secondary, 0.26)
    });
    let semantic_fill = context_ring_color(clamped, tokens);
    let fill_color = ThemeTokens::color(if active {
        semantic_fill
    } else {
        lerp_packed_rgba(semantic_fill, tokens.bg_pill, 0.14)
    });
    let bar_color = ThemeTokens::color(if clamped >= 0.80 {
        semantic_fill
    } else {
        tokens.text_primary
    });
    let percent_color = if breakdown.capacity_tokens.is_none() {
        tokens.text_secondary
    } else if clamped >= 0.95 {
        tokens.danger
    } else if clamped >= 0.80 {
        tokens.warning
    } else {
        tokens.text_secondary
    };
    let stroke_px = if active { 2.1 } else { 1.85 };

    div()
        .relative()
        .flex_shrink_0()
        .child(
            div()
                .id("context-usage-ring")
                .w(px(22.0))
                .h(px(22.0))
                .flex_shrink_0()
                .rounded(px(radius::TRIGGER))
                .border_1()
                .border_color(ThemeTokens::color(if focused {
                    tokens.border_focus
                } else {
                    0x0000_0000
                }))
                .bg(ThemeTokens::color(if active {
                    tokens.surface_subtle
                } else {
                    0x0000_0000
                }))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .track_focus(&app.context_ring_focus)
                .on_hover(cx.listener(|app, is_hovered: &bool, _w, cx| {
                    if app.state.set_context_ring_hovered(*is_hovered) {
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        if app.context_ring_focus.is_focused(window) {
                            if app.state.toggle_context_ring_popover() {
                                cx.notify();
                            }
                        } else {
                            app.context_ring_focus.focus(window);
                            app.state.set_context_ring_focused(true);
                            cx.notify();
                        }
                    }),
                )
                .child(
                    canvas(
                        |_bounds, _window, _cx| {},
                        move |bounds: Bounds<Pixels>, _, window, _cx| {
                            let center = bounds.center();
                            let radius = (f32::from(bounds.size.width)
                                .min(f32::from(bounds.size.height))
                                * 0.5
                                - 2.0)
                                .max(2.0);
                            let stroke = px(stroke_px);

                            if let Some(track) =
                                build_arc_path(center, radius, stroke, -FRAC_PI_2, TAU, 48)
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
                    .w(px(16.0))
                    .h(px(16.0)),
                ),
        )
        .when(popover_open, |wrap| {
            wrap.child(
                div().absolute().right_0().bottom(px(28.0)).child(deferred(
                    anchored()
                        .anchor(Corner::BottomRight)
                        .snap_to_window_with_margin(px(8.0))
                        .child(
                            div()
                                .id("context-usage-popover")
                                .occlude()
                                .w(px(248.0))
                                .px(px(14.0))
                                .py(px(11.0))
                                .rounded(px(radius::POPOVER))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_subtle))
                                .bg(ThemeTokens::color(tokens.popover_bg()))
                                .shadow(vec![BoxShadow {
                                    color: rgba(0x0000_0048).into(),
                                    offset: point(px(0.0), px(8.0)),
                                    blur_radius: px(22.0),
                                    spread_radius: px(0.0),
                                }])
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(font_size::TRIGGER))
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child("Context window"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(font_size::TRIGGER))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ThemeTokens::color(percent_color))
                                                .child(breakdown.percent_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(3.5))
                                        .rounded_full()
                                        .bg(ThemeTokens::color(tokens.bg_pill))
                                        .overflow_hidden()
                                        .when(clamped > 0.0, |track| {
                                            track.child(
                                                div()
                                                    .h_full()
                                                    .w(relative(clamped))
                                                    .min_w(px(3.5))
                                                    .rounded_full()
                                                    .bg(bar_color),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(px(font_size::BASE))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .whitespace_nowrap()
                                                .overflow_hidden()
                                                .child(breakdown.usage_label),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(font_size::TRIGGER))
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .whitespace_nowrap()
                                                .overflow_hidden()
                                                .child(breakdown.remaining_label),
                                        ),
                                ),
                        ),
                )),
            )
        })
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
        .left(px(0.0))
        .w(px(336.0))
        .p_2()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(popover_bg))
        .shadow(vec![BoxShadow {
            color: rgba(0x0000_0052).into(),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(0.0),
        }])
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
                .rounded(px(radius::ROW))
                .when(selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .when(!selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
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
        .p_1p5()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_lg()
        .flex()
        .flex_col()
        .gap_0p5();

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
                .px_2p5()
                .py_1p5()
                .rounded(px(radius::ROW))
                .when(selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .when(!selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    if app.state.accept_mention(&insert) {
                        let len = app.state.composer_text.len();
                        app.state.composer_selection = Some((len, len));
                        app.composer_reveal_caret = true;
                    }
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
        .p_1p5()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_lg()
        .flex()
        .flex_col()
        .gap_0p5();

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
                .px_2p5()
                .py_1p5()
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.composer_text = format!("{cmd_owned} ");
                    app.state.composer_selection = None;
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

fn format_model_selector_tooltip(display_name: &str, reasoning: Option<ReasoningLevel>) -> String {
    let name = sanitize_single_line(display_name);
    let name = name.trim();
    match (name.is_empty(), reasoning) {
        (true, _) => "Select model & reasoning mode".to_string(),
        (false, Some(lvl)) => {
            format!(
                "{name} · {} — Select model & reasoning mode",
                lvl.tick_label()
            )
        }
        (false, None) => format!("{name} — Select model & reasoning mode"),
    }
}

const COMPOSER_INVITATION: &str = "Ask Zeal anything, @ to mention…";

fn composer_text_display(state: &crate::state::GuiState) -> String {
    if !state.composer_text.is_empty() {
        return state.composer_text.clone();
    }
    let has_pending_submission = state.pending_submission.as_ref().is_some_and(|p| {
        !p.restored && state.active_session_id.as_deref() == Some(p.session_id.as_str())
    });
    let has_pending_worktree_prompt = state
        .pending_worktree_prompt
        .as_ref()
        .is_some_and(|p| state.active_session_id.as_deref() == Some(p.session_id.as_str()));
    let show_invitation = state.is_launchpad()
        && !state.replaying
        && !state.streaming
        && !has_pending_submission
        && !has_pending_worktree_prompt;
    if show_invitation {
        COMPOSER_INVITATION.to_string()
    } else {
        String::new()
    }
}

fn format_branch_tooltip(execution_dir: &str, branch_label: &str) -> String {
    let dir = sanitize_single_line(execution_dir);
    let branch = sanitize_single_line(branch_label);
    if dir.trim().is_empty() {
        branch
    } else {
        format!("{dir} · {branch}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_selector_tooltip_preserves_full_name_and_sanitizes_controls() {
        let long_model = format!("claude-opus-4-7-{}\n\t\u{202E}beta", "x".repeat(120));
        let tip = format_model_selector_tooltip(&long_model, Some(ReasoningLevel::High));
        assert!(tip.contains(&"x".repeat(120)));
        assert!(tip.contains("High"));
        assert!(tip.contains("Select model & reasoning mode"));
        assert!(!tip.contains('\n'));
        assert!(!tip.contains('\t'));
        assert!(!tip.contains('\u{202E}'));

        let no_reasoning = format_model_selector_tooltip("GPT-5.2", None);
        assert_eq!(no_reasoning, "GPT-5.2 — Select model & reasoning mode");

        let off_reasoning = format_model_selector_tooltip("GPT-5.2", Some(ReasoningLevel::Off));
        assert_eq!(
            off_reasoning,
            "GPT-5.2 · Off — Select model & reasoning mode"
        );

        assert_eq!(
            format_model_selector_tooltip("   \n ", Some(ReasoningLevel::High)),
            "Select model & reasoning mode"
        );
    }

    #[test]
    fn branch_tooltip_preserves_full_path_and_branch_and_sanitizes_controls() {
        let long_branch = format!("feature/{}\r\n\u{202E}issue-174", "seg-".repeat(30));
        let dir = "C:\\work\\very-long-repo\tname";
        let tip = format_branch_tooltip(dir, &long_branch);
        assert!(tip.contains(&"seg-".repeat(30)));
        assert!(tip.contains("issue-174"));
        assert!(tip.contains("C:\\work\\very-long-repo name"));
        assert!(!tip.contains('\r'));
        assert!(!tip.contains('\n'));
        assert!(!tip.contains('\t'));
        assert!(!tip.contains('\u{202E}'));

        assert_eq!(format_branch_tooltip("  ", "main"), "main");
    }

    #[test]
    fn footer_max_widths_fit_within_standard_column() {
        // 720px composer column minus px_1 (4px * 2) horizontal padding.
        const COLUMN_INNER_PX: f32 = 720.0 - 8.0;
        // Conservative estimates for non-truncating controls: Worktree + lock,
        // Supervised + icon, context ring, and inter-group gaps.
        const CHECKOUT_EST_PX: f32 = 100.0;
        const ACCESS_AND_RING_EST_PX: f32 = 140.0;
        const GAPS_PX: f32 = 24.0;
        let worst_case = COMPOSER_MODEL_MAX_W_PX
            + COMPOSER_BRANCH_MAX_W_PX
            + CHECKOUT_EST_PX
            + ACCESS_AND_RING_EST_PX
            + GAPS_PX;
        assert!(
            worst_case <= COLUMN_INNER_PX,
            "worst-case footer width {worst_case}px exceeds {COLUMN_INNER_PX}px"
        );
        // Individual capped controls also remain narrower than a narrow wrapped column.
        const {
            assert!(COMPOSER_MODEL_MAX_W_PX <= 240.0);
            assert!(COMPOSER_BRANCH_MAX_W_PX <= 200.0);
        }
    }

    #[test]
    fn composer_viewport_preserves_resting_min_height_and_caps_multiline_growth() {
        // 1082x762 window with both panes open -> ~458x716 center conversation pane.
        let active = compute_composer_viewport(&ComposerViewportInput {
            conversation_w: 458.0,
            conversation_h: 716.0,
            rem_size_px: 16.0,
            compact: false,
            is_launchpad: false,
            has_launchpad_pills: false,
            has_pending_approval: false,
            has_session_plan: false,
            has_provider_off_notice: false,
            has_attachments: false,
        });
        assert_eq!(active.min_editor_h, 36.0);
        assert!(active.max_editor_h >= 120.0 && active.max_editor_h <= 280.0);

        let compact_active = compute_composer_viewport(&ComposerViewportInput {
            conversation_w: 458.0,
            conversation_h: 716.0,
            rem_size_px: 16.0,
            compact: true,
            is_launchpad: false,
            has_launchpad_pills: false,
            has_pending_approval: false,
            has_session_plan: false,
            has_provider_off_notice: false,
            has_attachments: false,
        });
        assert_eq!(compact_active.min_editor_h, 28.0);

        let launchpad = compute_composer_viewport(&ComposerViewportInput {
            conversation_w: 458.0,
            conversation_h: 716.0,
            rem_size_px: 16.0,
            compact: false,
            is_launchpad: true,
            has_launchpad_pills: true,
            has_pending_approval: false,
            has_session_plan: false,
            has_provider_off_notice: false,
            has_attachments: false,
        });
        assert_eq!(launchpad.min_editor_h, 36.0);
        assert!(launchpad.max_editor_h >= active.max_editor_h);
        assert!(launchpad.max_editor_h <= 360.0);
    }

    #[test]
    fn composer_viewport_reserves_permissions_plan_chips_and_125_percent_scale() {
        let base = ComposerViewportInput {
            conversation_w: 458.0,
            conversation_h: 716.0,
            rem_size_px: 16.0,
            compact: false,
            is_launchpad: false,
            has_launchpad_pills: false,
            has_pending_approval: false,
            has_session_plan: false,
            has_provider_off_notice: false,
            has_attachments: false,
        };
        let plain = compute_composer_viewport(&base);
        let with_approval = compute_composer_viewport(&ComposerViewportInput {
            has_pending_approval: true,
            ..base
        });
        assert!(
            with_approval.max_editor_h < plain.max_editor_h,
            "pending permission card must shrink max editor height: {} vs {}",
            with_approval.max_editor_h,
            plain.max_editor_h
        );

        let with_chips_and_scale = compute_composer_viewport(&ComposerViewportInput {
            rem_size_px: 16.0 * (18.0 / 14.0),
            has_pending_approval: true,
            has_session_plan: true,
            has_provider_off_notice: true,
            has_attachments: true,
            ..base
        });
        assert!(with_chips_and_scale.max_chips_h >= 32.0);
        assert!(with_chips_and_scale.max_chips_h <= 104.0);
        assert!(with_chips_and_scale.max_editor_h >= with_chips_and_scale.min_editor_h);
        assert!(with_chips_and_scale.max_editor_h <= with_approval.max_editor_h);

        // Very short pane still keeps at least the resting 1-line editor height and finite values.
        let tiny = compute_composer_viewport(&ComposerViewportInput {
            conversation_w: 360.0,
            conversation_h: 280.0,
            rem_size_px: 20.0,
            has_pending_approval: true,
            has_attachments: true,
            ..base
        });
        assert!(tiny.max_editor_h.is_finite());
        assert!(tiny.max_chips_h.is_finite());
        assert!(tiny.max_editor_h >= tiny.min_editor_h);

        let non_finite = compute_composer_viewport(&ComposerViewportInput {
            conversation_w: f32::NAN,
            conversation_h: f32::INFINITY,
            rem_size_px: 0.0,
            ..base
        });
        assert!(non_finite.max_editor_h.is_finite());
        assert!(non_finite.max_editor_h >= non_finite.min_editor_h);
    }

    #[test]
    fn caret_scroll_offset_keeps_active_line_visible_without_jumping() {
        // Caret already inside viewport [100, 300]: offset stays untouched.
        let steady = compute_caret_scroll_offset(-40.0, 400.0, 100.0, 200.0, 180.0, 20.0);
        assert!((steady - (-40.0)).abs() < 0.01);

        // Caret below viewport bottom (line 36 at y=680): scrolls down to reveal it.
        let down = compute_caret_scroll_offset(0.0, 420.0, 100.0, 200.0, 680.0, 20.0);
        assert!((down - (-405.0)).abs() < 0.01, "got {down}");

        // Caret above viewport top (line 1 at y=40): scrolls up to reveal it.
        let up = compute_caret_scroll_offset(-300.0, 420.0, 100.0, 200.0, 40.0, 20.0);
        assert!((up - (-235.0)).abs() < 0.01, "got {up}");

        // Clamps to top (0.0) when caret is way above.
        let top_clamped = compute_caret_scroll_offset(-30.0, 420.0, 100.0, 200.0, 10.0, 20.0);
        assert_eq!(top_clamped, 0.0);

        // Draft shrank so max_offset is now 0: resets stale negative offset to 0.
        let reset = compute_caret_scroll_offset(-240.0, 0.0, 100.0, 200.0, 100.0, 20.0);
        assert_eq!(reset, 0.0);
    }

    #[test]
    fn composer_fixture_36_steps_preserves_text_on_line_1_and_36_edits_and_fits_125_percent() {
        use crate::text_cursor::{CursorStep, insert_at_selection, move_selection};

        // Build the 36-step (~2,000 char) fixture from issue #217.
        let fixture: String = (1..=36)
            .map(|n| {
                format!("{n}. Inspect composer height cap, caret scroll, and footer reachability.")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(fixture.len() > 1900);

        let mut draft = String::new();
        let mut selection = None;
        insert_at_selection(&mut draft, &mut selection, &fixture);
        assert_eq!(draft, fixture);

        // Edit line 36 (at the end).
        insert_at_selection(&mut draft, &mut selection, " [edited-36]");
        assert!(draft.ends_with(" [edited-36]"));

        // Move up 35 lines to line 1, go to line start, and edit line 1.
        for _ in 0..35 {
            move_selection(&draft, &mut selection, CursorStep::Up, false);
        }
        move_selection(&draft, &mut selection, CursorStep::LineStart, false);
        insert_at_selection(&mut draft, &mut selection, "[edited-1] ");
        assert!(draft.starts_with("[edited-1] 1. "));
        assert!(draft.ends_with(" [edited-36]"));
        assert_eq!(draft.lines().count(), 36);

        // Verify viewport budget at 1082x762 with both panes open at 100% and 125% text size
        // for both empty (launchpad) and active chats, with and without chips/approvals.
        for &rem_size_px in &[16.0_f32, 20.0_f32] {
            for &is_launchpad in &[true, false] {
                for &conversation_w in &[458.0_f32, 1050.0_f32] {
                    let budget = compute_composer_viewport(&ComposerViewportInput {
                        conversation_w,
                        conversation_h: 716.0,
                        rem_size_px,
                        compact: false,
                        is_launchpad,
                        has_launchpad_pills: is_launchpad,
                        has_pending_approval: !is_launchpad,
                        has_session_plan: false,
                        has_provider_off_notice: false,
                        has_attachments: true,
                    });
                    assert_eq!(budget.min_editor_h, 36.0);
                    assert!(budget.max_editor_h >= budget.min_editor_h);
                    assert!(budget.max_editor_h + budget.max_chips_h < 716.0);
                }
            }
        }

        // Clearing the draft restores empty text and scroll resets to 0.0.
        draft.clear();
        selection = None;
        assert!(draft.is_empty());
        assert_eq!(caret_index(&draft, selection), 0);
        assert_eq!(
            compute_caret_scroll_offset(-320.0, 0.0, 100.0, 200.0, 100.0, 20.0),
            0.0
        );
    }

    #[test]
    fn resize_keeps_end_caret_visible_without_typing_and_respects_manual_scroll_away() {
        // Initial layout at 1082x762: viewport height 272px, end caret (step 36) visible at bottom.
        let initial = plan_composer_scroll_on_layout(
            None,
            true,
            0.0,
            268.0,
            400.0,
            680.0,
            272.0,
            Some((915.0, 20.0)),
        );
        assert_eq!(initial.target_y, -268.0);
        assert!(initial.next_snapshot.caret_visible);

        // Window shrinks to 1082x540 without any typing (reveal_caret = false):
        // viewport height drops to 190px and max_offset grows to 350px, pushing step 36 below vp_bottom.
        let after_short_resize = plan_composer_scroll_on_layout(
            Some(initial.next_snapshot),
            false,
            -268.0,
            350.0,
            280.0,
            680.0,
            190.0,
            Some((527.0, 20.0)),
        );
        assert_eq!(after_short_resize.target_y, -350.0);
        assert!(after_short_resize.next_snapshot.caret_visible);

        // Right pane opens so width narrows from 680px to 410px and text wraps taller (max_offset=460):
        // caret stays visible automatically without typing.
        let after_pane_toggle = plan_composer_scroll_on_layout(
            Some(after_short_resize.next_snapshot),
            false,
            -350.0,
            460.0,
            280.0,
            410.0,
            190.0,
            Some((555.0, 20.0)),
        );
        assert_eq!(after_pane_toggle.target_y, -460.0);
        assert!(after_pane_toggle.next_snapshot.caret_visible);

        // User manually scrolls up to line 1 while caret remains on step 36 (below viewport):
        let scrolled_away = plan_composer_scroll_on_layout(
            Some(after_pane_toggle.next_snapshot),
            false,
            0.0,
            460.0,
            280.0,
            410.0,
            190.0,
            Some((915.0, 20.0)),
        );
        assert_eq!(scrolled_away.target_y, 0.0);
        assert!(!scrolled_away.next_snapshot.caret_visible);

        // Subsequent resize does NOT jump away from line 1 since caret was not visible.
        let resized_while_scrolled_away = plan_composer_scroll_on_layout(
            Some(scrolled_away.next_snapshot),
            false,
            0.0,
            500.0,
            260.0,
            410.0,
            150.0,
            Some((895.0, 20.0)),
        );
        assert_eq!(resized_while_scrolled_away.target_y, 0.0);
        assert!(!resized_while_scrolled_away.next_snapshot.caret_visible);
    }

    #[test]
    fn model_popover_budget_preserves_footer_in_short_window() {
        assert_eq!(MODEL_POPOVER_WIDTH_PX, 296.0);
        let tall = compute_model_popover_budget(800.0, true, 0);
        assert_eq!(tall.max_list_h, 204.0);
        assert_eq!(tall.max_popover_h, 784.0);

        // Short window with slider + 2 notice blocks shrinks the scrollable list
        // so the reasoning slider footer stays inside the popover bounds.
        let short = compute_model_popover_budget(320.0, true, 2);
        assert_eq!(short.max_popover_h, 304.0);
        assert!(short.max_list_h < 204.0);
        assert!(short.max_list_h >= 56.0);
        assert!(short.max_list_h + 38.0 + 78.0 + 96.0 <= short.max_popover_h);
    }

    #[test]
    fn model_popover_placement_prefers_above_and_clamps_both_shapes() {
        // Unmeasured bounds default to upward clamped to viewport minus margins.
        let unknown = resolve_model_popover_placement(720.0, None);
        assert!(!unknown.open_downward);
        assert_eq!(unknown.max_popover_h, 704.0);

        // Centered launchpad on a tall window opens upward with full room.
        let launchpad_tall = resolve_model_popover_placement(760.0, Some((420.0, 446.0)));
        assert!(!launchpad_tall.open_downward);
        assert_eq!(launchpad_tall.max_popover_h, 404.0);

        // Centered launchpad on a short window still opens upward and clamps height.
        let launchpad_short = resolve_model_popover_placement(360.0, Some((200.0, 226.0)));
        assert!(!launchpad_short.open_downward);
        assert_eq!(launchpad_short.max_popover_h, 184.0);

        // Docked bottom composer on a tall window opens upward.
        let docked_tall = resolve_model_popover_placement(760.0, Some((700.0, 726.0)));
        assert!(!docked_tall.open_downward);
        assert_eq!(docked_tall.max_popover_h, 684.0);

        // Trigger pinned near the very top edge flips downward only when above is cramped.
        let top_cramped = resolve_model_popover_placement(500.0, Some((90.0, 116.0)));
        assert!(top_cramped.open_downward);
        assert_eq!(top_cramped.max_popover_h, 368.0);
    }

    #[test]
    fn composer_invitation_only_shows_on_idle_empty_launchpad() {
        use crate::state::{GuiState, PendingWorktreePrompt};
        use zeal_protocol::{EventEnvelope, ServerEvent};

        let env = |session_id: &str, seq, event| EventEnvelope {
            session_id: session_id.to_string(),
            seq,
            event,
        };

        let replay_empty = |state: &mut GuiState, id: &str| {
            state.select_session(id.to_string());
            assert!(state.replaying);
            assert_eq!(composer_text_display(state), "");
            state.apply_event(env(
                id,
                0,
                ServerEvent::ReplayComplete {
                    session_id: id.to_string(),
                    last_seq: 0,
                },
            ));
        };
        let mut state = GuiState::new(r"C:\repo".to_string());
        assert_eq!(composer_text_display(&state), COMPOSER_INVITATION);
        replay_empty(&mut state, "s1");
        assert_eq!(composer_text_display(&state), COMPOSER_INVITATION);

        // Draft text is preserved verbatim.
        state.composer_text = "draft @file".to_string();
        assert_eq!(composer_text_display(&state), "draft @file");

        // First send clears composer before UserMessage echoes back: no flash.
        state.track_submission("s1".to_string(), "hi".to_string(), "hi".to_string());
        state.clear_composer();
        assert!(state.is_launchpad());
        assert_eq!(
            composer_text_display(&state),
            "",
            "no invitation flash between submit and UserMessage"
        );

        // Switching to a different empty session ignores s1's pending submission.
        replay_empty(&mut state, "s2");
        assert_eq!(composer_text_display(&state), COMPOSER_INVITATION);

        // Worktree-pending first send also suppresses invitation flash.
        state.queue_worktree_prompt(PendingWorktreePrompt {
            session_id: "s2".to_string(),
            content: "hi".to_string(),
            raw_input: "hi".to_string(),
            attached_files: Vec::new(),
        });
        assert_eq!(
            composer_text_display(&state),
            "",
            "no invitation flash while awaiting worktree creation"
        );
        state.pending_worktree_prompt = None;
        state.worktree_pending = false;
        assert_eq!(composer_text_display(&state), COMPOSER_INVITATION);

        // Switching back to s1 with an unconfirmed text submission restores its draft.
        replay_empty(&mut state, "s1");
        assert_eq!(composer_text_display(&state), "hi");
        state.clear_composer();
        assert_eq!(composer_text_display(&state), COMPOSER_INVITATION);

        // Rejected empty submission marks pending as restored and returns the invitation.
        state.track_submission("s1".to_string(), "[attachment]".to_string(), String::new());
        assert_eq!(composer_text_display(&state), "");
        state.apply_event(env(
            "s1",
            0,
            ServerEvent::CommandRejected {
                reason: "rejected".to_string(),
            },
        ));
        assert_eq!(composer_text_display(&state), COMPOSER_INVITATION);

        // Streaming before UserMessage stays blank.
        state.apply_event(env(
            "s1",
            1,
            ServerEvent::AgentStateChanged {
                state: "streaming".to_string(),
            },
        ));
        assert_eq!(composer_text_display(&state), "");

        // Established chat stays blank through streaming, completion, cancellation, and failure.
        state.apply_event(env(
            "s1",
            2,
            ServerEvent::UserMessage {
                content: "First question".to_string(),
            },
        ));
        assert!(!state.is_launchpad());
        assert_eq!(composer_text_display(&state), "");

        state.apply_event(env("s1", 3, ServerEvent::TurnCompleted));
        assert_eq!(composer_text_display(&state), "");

        state.apply_event(env("s1", 4, ServerEvent::TurnCancelled));
        assert_eq!(composer_text_display(&state), "");

        state.apply_event(env(
            "s1",
            5,
            ServerEvent::Error {
                message: "boom".to_string(),
            },
        ));
        assert_eq!(composer_text_display(&state), "");

        // Draft and clear inside an established chat never restore the invitation.
        state.composer_text = "follow-up".to_string();
        assert_eq!(composer_text_display(&state), "follow-up");
        state.clear_composer();
        assert_eq!(composer_text_display(&state), "");

        // Switching to an existing chat suppresses the invitation during replay.
        state.select_session("s3".to_string());
        assert!(state.replaying);
        assert_eq!(composer_text_display(&state), "");
        state.apply_event(env(
            "s3",
            1,
            ServerEvent::UserMessage {
                content: "Earlier".to_string(),
            },
        ));
        state.apply_event(env(
            "s3",
            1,
            ServerEvent::ReplayComplete {
                session_id: "s3".to_string(),
                last_seq: 1,
            },
        ));
        assert_eq!(composer_text_display(&state), "");
    }
}
