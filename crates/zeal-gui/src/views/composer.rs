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
use crate::models::{ReasoningLevel, filter_provider_groups, has_any_connected_provider};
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

    let text_display = if state.composer_text.is_empty() {
        if running {
            "Add a follow-up for after this turn…".to_string()
        } else {
            "Ask Zeal anything, @ to mention…".to_string()
        }
    } else {
        state.composer_text.clone()
    };

    let compact = state.appearance.density.is_compact();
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
    let open_downward = dock_progress < 0.5;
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
                        .w_full()
                        .min_w_0()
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
                                div()
                                    .relative()
                                    .w_full()
                                    .min_w_0()
                                    .pl(px(2.0))
                                    .child(styled)
                                    .when(show_caret, |el| {
                                        el.child(
                                            canvas(
                                                |_bounds, _window, _cx| (),
                                                move |_bounds, (), window, _cx| {
                                                    if let Some(pos) =
                                                        layout.position_for_index(caret_idx)
                                                    {
                                                        let height = layout.line_height();
                                                        window.paint_quad(quad(
                                                            Bounds::new(pos, size(px(1.5), height)),
                                                            Corners::default(),
                                                            caret_color,
                                                            Edges::default(),
                                                            gpui::transparent_black(),
                                                            gpui::BorderStyle::default(),
                                                        ));
                                                    }
                                                },
                                            )
                                            .absolute()
                                            .inset_0()
                                            .size_full(),
                                        )
                                    })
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
                                        .min_h(px(28.0))
                                        .flex()
                                        .items_center()
                                        .overflow_hidden()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                                                app.state.focus_composer();
                                                app.last_caret_activity = Instant::now();
                                                app.caret_visible = true;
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
                                                if running {
                                                    "Queue message for after this turn (Enter)"
                                                } else {
                                                    "Send message (Enter)"
                                                },
                                                tokens,
                                            ))
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                app.submit_composer(cx);
                                            })),
                                    )
                                })
                                .when(running, |row| {
                                    row.child(
                                        div()
                                            .id("stop-turn-btn")
                                            .when(!state.cancelling, |el| el.cursor_pointer())
                                            .flex_shrink_0()
                                            .size(px(28.0))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(ThemeTokens::color(tokens.border_subtle))
                                            .bg(ThemeTokens::color(tokens.surface_subtle))
                                            .hover(|s| {
                                                s.bg(ThemeTokens::color(tokens.surface_active_item))
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(lucide_icon(
                                                Icon::Square,
                                                12.0,
                                                if state.cancelling {
                                                    tokens.text_muted
                                                } else {
                                                    tokens.text_primary
                                                },
                                            ))
                                            .tooltip(text_tooltip(
                                                if state.cancelling {
                                                    "Stopping…"
                                                } else if waiting > 0 {
                                                    "Stop this turn and the waiting messages (Esc)"
                                                } else {
                                                    "Stop this turn (Esc)"
                                                },
                                                tokens,
                                            ))
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                app.stop_turn(cx);
                                            })),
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
            el.child(render_model_popover_anchored(
                app,
                open_downward,
                true,
                tokens,
                cx,
            ))
        })
        .when(state.autonomy_menu_open, |el| {
            el.child(render_autonomy_popover(app, tokens, cx))
        })
}

pub(crate) fn render_model_popover_anchored(
    app: &ZealGuiApp,
    open_downward: bool,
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
    let search_query = state.model_search_query.trim();
    let visible_groups = if search_query.is_empty() {
        all_groups
    } else {
        filter_provider_groups(&all_groups, search_query)
    };
    let active_spec = app.picker_spec();
    let active_reasoning = app.picker_reasoning();
    let display_reasoning = app.reasoning_drag_preview_level.or(active_reasoning);
    let any_connected =
        has_any_connected_provider(&state.settings.provider_keys, &state.available_backends);
    let streaming = app.picker_locked();
    let missing = state.missing_providers(app.side_model_menu_tab.is_some());
    let popover_bg = tokens.popover_bg();
    let search_focused =
        state.key_target() == KeyTarget::ModelSearch || app.side_model_menu_tab.is_some();
    let total_visible_rows: usize = visible_groups.iter().map(|g| g.models.len()).sum();
    let focused_row_idx = super::clamp_picker_index(app.model_picker_selected, total_visible_rows);

    // Pinned top search input in a soft borderless pill (compact ~80% sizing)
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

    // Compact single-column grouped model list (~80% height) so header & reasoning footer never clip
    let mut model_list = div()
        .id("model-selector-list")
        .track_scroll(&app.model_list_scroll)
        .w_full()
        .max_h(px(176.0))
        .overflow_y_scroll()
        .px_1p5()
        .py_0p5()
        .flex()
        .flex_col()
        .gap(px(1.0));

    if visible_groups.is_empty() {
        model_list = model_list.child(
            div()
                .py_4()
                .px_2p5()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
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
                ),
        );
    } else {
        let mut row_uid = 0usize;
        for (g_idx, group) in visible_groups.iter().enumerate() {
            model_list = model_list.child(
                div()
                    .px_2()
                    .pt(px(if g_idx == 0 { 2.0 } else { 7.0 }))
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
                            .child(match group.brand.connection_label() {
                                "" => group.brand.label().to_string(),
                                how => format!("{} · {how}", group.brand.label()),
                            }),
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
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child(sanitize_single_line(&spec.display_name)),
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

    let effort_footer =
        render_thermal_matrix_slider(app, &active_spec, display_reasoning, tokens, cx);

    let popover = div()
        .id("model-selector-popover")
        .occlude()
        .when(!open_downward, |el| {
            let el = el.absolute().bottom(px(36.0));
            if align_right {
                el.right(px(0.0))
            } else {
                el.left(px(0.0))
            }
        })
        .w(px(256.0))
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
        .when(!missing.is_empty(), |card| {
            let text = if any_connected {
                let names: Vec<&str> = missing.iter().map(|brand| brand.label()).collect();
                format!("Unavailable: {}", names.join(", "))
            } else {
                "No providers connected".to_string()
            };
            let api = missing.iter().any(|b| b.connection_label() == "API");
            let cli = missing.iter().any(|b| b.connection_label() == "CLI");
            let link = |id: &'static str, label: &'static str, section: SettingsSection| {
                div()
                    .id(id)
                    .cursor_pointer()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(radius::TRIGGER))
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(label)
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.dismiss_model_picker(false);
                        app.open_settings(section, cx);
                    }))
            };
            card.child(
                div()
                    .mx_2()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child(text),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_1p5()
                            .when(api, |row| {
                                row.child(link(
                                    "open-models-settings-btn",
                                    "Models & Keys",
                                    SettingsSection::Models,
                                ))
                            })
                            .when(cli, |row| {
                                row.child(link(
                                    "open-agents-settings-btn",
                                    "Agents",
                                    SettingsSection::Agents,
                                ))
                            }),
                    ),
            )
        })
        .when(!app.state.catalog_notices().is_empty(), |card| {
            let notices = app.state.catalog_notices();
            let checking = app.checking_providers;
            card.child(
                div()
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
                            .child(if checking { "Checking…" } else { "Refresh" })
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
                    el.opacity(delta).bottom(px(28.0 + delta * 8.0))
                }
            },
        );
    if !open_downward {
        return popover.into_any_element();
    }
    // Below a new chat's composer the popup can be taller than the room left, so it
    // moves up as far as it needs to stay in the window.
    let anchor = div().absolute().top_full();
    let anchor = if align_right {
        anchor.right(px(0.0))
    } else {
        anchor.left(px(0.0))
    };
    anchor
        .child(
            anchored()
                .anchor(if align_right {
                    Corner::TopRight
                } else {
                    Corner::TopLeft
                })
                .snap_to_window_with_margin(px(8.0))
                .child(popover),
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
}
