//! Multi-line composer with `@` mention popover, `/` slash hint popover,
//! backend/model badge, Local/Worktree toggle, Git branch badge, dedicated
//! Autonomy / Workspace Trust popover selector, and dynamic circular context
//! window ring.

use crate::actions::{KeyTarget, sanitize_single_line};
use crate::anim::{
    MODEL_POPUP_DURATION, context_ring_color, ease_out_cubic, nearest_stop_index, popup_duration,
    slider_fraction_from_x, stop_fraction, thermal_color_at_fraction, thermal_reasoning_color,
    with_packed_alpha,
};
use crate::icons::{Icon, lucide_icon, provider_brand_color, provider_logo};
use crate::models::{
    ModelSpec, ReasoningLevel, filter_provider_groups, has_any_connected_provider,
};
use crate::settings_model::{SettingsSection, format_compact_number};
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Animation, AnimationExt, Bounds, Context, Corners, Edges, FontWeight, HighlightStyle,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, PathBuilder, Pixels,
    Point, Styled, StyledText, canvas, div, point, prelude::*, px, quad, size,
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
    let theme_mode = state.theme_mode;
    let active_spec = state.active_model_spec();
    let active_reasoning = state.active_reasoning_level();
    let brand_color = provider_brand_color(active_spec.provider, theme_mode);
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
                            .items_center()
                            .when(focused, |row| {
                                row.child(caret_bar(app.caret_visible, 15.0, tokens))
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
                                row.child(caret_bar(app.caret_visible, 15.0, tokens))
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
                                .tooltip(text_tooltip("Attach files or images", tokens))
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
                                .tooltip(text_tooltip("Send message (Enter)", tokens))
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
                        .child({
                            let pill_reasoning =
                                active_reasoning.filter(|&lvl| lvl != ReasoningLevel::Off);
                            div()
                                .id("model-selector-btn")
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .border_1()
                                .border_color(ThemeTokens::color(if state.model_menu_open {
                                    tokens.border_hairline
                                } else {
                                    0x0000_0000
                                }))
                                .bg(ThemeTokens::color(if state.model_menu_open {
                                    tokens.bg_surface_elevated
                                } else {
                                    tokens.bg_pill
                                }))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(provider_logo(active_spec.provider, 13.0, brand_color))
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(sanitize_single_line(&active_spec.display_name)),
                                )
                                .when_some(pill_reasoning, |btn, lvl| {
                                    let chip_color =
                                        thermal_reasoning_color(lvl, theme_mode, tokens);
                                    btn.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(ThemeTokens::color(with_packed_alpha(
                                                chip_color, 0.16,
                                            )))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(chip_color))
                                            .child(lvl.tick_label()),
                                    )
                                })
                                .child(lucide_icon(
                                    if state.model_menu_open {
                                        Icon::ChevronUp
                                    } else {
                                        Icon::ChevronDown
                                    },
                                    12.0,
                                    tokens.text_muted,
                                ))
                                .tooltip(text_tooltip("Select model & reasoning mode", tokens))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        app.state.model_menu_open = !app.state.model_menu_open;
                                        if app.state.model_menu_open {
                                            app.state.autonomy_menu_open = false;
                                            app.state.slash_open = false;
                                            app.state.mention_suggestions.clear();
                                        } else {
                                            app.reasoning_dragging = false;
                                            app.reasoning_drag_fraction = None;
                                            app.reasoning_drag_preview_level = None;
                                        }
                                        cx.notify();
                                    }),
                                )
                        })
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
                                .tooltip(text_tooltip(
                                    "Toggle between local checkout and isolated Git worktree",
                                    tokens,
                                ))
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
                                .tooltip(text_tooltip(
                                    "Change autonomy mode & workspace trust",
                                    tokens,
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                        app.state.autonomy_menu_open =
                                            !app.state.autonomy_menu_open;
                                        if app.state.autonomy_menu_open {
                                            app.state.model_menu_open = false;
                                            app.reasoning_dragging = false;
                                            app.reasoning_drag_fraction = None;
                                            app.reasoning_drag_preview_level = None;
                                            app.state.slash_open = false;
                                            app.state.mention_suggestions.clear();
                                        }
                                        cx.notify();
                                    }),
                                ),
                        )
                        // Dynamic animated circular context-window ring
                        .child(render_context_ring(
                            ring_fill,
                            state
                                .context_gauge
                                .input_tokens
                                .saturating_add(state.context_gauge.output_tokens),
                            state.context_gauge.window_tokens,
                            tokens,
                        )),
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
            el.child(render_model_popover(app, tokens, cx))
        })
        .when(state.model_menu_open, |el| {
            el.when_some(app.hovered_model_spec.clone(), |outer, hovered| {
                outer.child(render_model_detail_card(&hovered, state.theme_mode, tokens))
            })
        })
        .when(state.autonomy_menu_open, |el| {
            el.child(render_autonomy_popover(app, tokens, cx))
        })
}

fn render_model_popover(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let theme_mode = state.theme_mode;
    let reduced_motion = state.appearance.reduced_motion;
    let dur = if reduced_motion {
        std::time::Duration::from_millis(1)
    } else {
        MODEL_POPUP_DURATION
    };
    let all_groups = state.visible_model_groups();
    let groups = filter_provider_groups(&all_groups, &state.model_search_query);
    let active_spec = state.active_model_spec();
    let active_reasoning = state.active_reasoning_level();
    let display_reasoning = app.reasoning_drag_preview_level.or(active_reasoning);
    let any_connected =
        has_any_connected_provider(&state.settings.provider_keys, &state.available_backends);
    let streaming = state.streaming;
    let popover_bg = tokens.popover_bg();
    let search_query = &state.model_search_query;
    let search_focused = state.key_target() == KeyTarget::ModelSearch;

    // HeroUI Pro `ModelSelector.Search` secondary search field
    let search_bar = div().px_2().pt_2().pb_1().child(
        div()
            .id("model-selector-search")
            .w_full()
            .px_2p5()
            .py_1p5()
            .rounded_xl()
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .bg(ThemeTokens::color(tokens.bg_surface_elevated))
            .flex()
            .items_center()
            .gap_2()
            .child(lucide_icon(Icon::Search, 13.0, tokens.text_muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(ThemeTokens::color(if search_query.is_empty() {
                        tokens.text_muted
                    } else {
                        tokens.text_primary
                    }))
                    .when(search_focused && search_query.is_empty(), |row| {
                        row.child(caret_bar(app.caret_visible, 13.0, tokens))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(if search_query.is_empty() {
                                "Search models…".to_string()
                            } else {
                                sanitize_single_line(search_query)
                            }),
                    )
                    .when(search_focused && !search_query.is_empty(), |row| {
                        row.child(caret_bar(app.caret_visible, 13.0, tokens))
                    }),
            )
            .when(!search_query.is_empty(), |bar| {
                bar.child(
                    div()
                        .id("model-search-clear")
                        .cursor_pointer()
                        .p_0p5()
                        .rounded_full()
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.model_search_query.clear();
                            cx.notify();
                        })),
                )
            }),
    );

    let mut list = div()
        .id("model-selector-list")
        .max_h(px(260.0))
        .overflow_y_scroll()
        .px_2()
        .py_1()
        .flex()
        .flex_col()
        .gap_0p5();

    if groups.is_empty() {
        list = list.child(
            div()
                .py_6()
                .px_3()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("No models found"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Try a different model or provider name."),
                ),
        );
    }

    let mut row_uid = 0usize;
    for (g_idx, group) in groups.iter().enumerate() {
        if g_idx > 0 {
            list = list.child(
                div()
                    .my_1()
                    .h(px(1.0))
                    .w_full()
                    .bg(ThemeTokens::color(tokens.border_hairline)),
            );
        }
        let brand_color = provider_brand_color(group.brand, theme_mode);
        list = list.child(
            div()
                .px_2()
                .pt_1()
                .pb_1()
                .flex()
                .items_center()
                .gap_1p5()
                .child(provider_logo(group.brand, 12.0, brand_color))
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(group.brand.section_title()),
                ),
        );

        for spec in &group.models {
            let selected = spec.backend == active_spec.backend
                && spec.id == active_spec.id
                && spec.acp_agent == active_spec.acp_agent;
            let spec_for_click = spec.clone();
            let spec_for_hover = spec.clone();
            let ctx_label = spec.context_window_label();
            let id_idx = row_uid;
            row_uid += 1;

            list = list.child(
                div()
                    .id(("model-opt", id_idx))
                    .when(!streaming, |el| el.cursor_pointer())
                    .when(streaming, |el| el.opacity(0.55))
                    .px_2p5()
                    .py_1p5()
                    .rounded_xl()
                    .bg(ThemeTokens::color(if selected {
                        tokens.bg_pill
                    } else {
                        popover_bg
                    }))
                    .when(!streaming, |el| {
                        el.hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_hover(cx.listener(move |app, &hovered, _w, cx| {
                        if hovered {
                            app.hovered_model_spec = Some(spec_for_hover.clone());
                            cx.notify();
                        } else if app.hovered_model_spec.as_ref().is_some_and(|cur| {
                            cur.id == spec_for_hover.id
                                && cur.backend == spec_for_hover.backend
                                && cur.acp_agent == spec_for_hover.acp_agent
                        }) {
                            app.hovered_model_spec = None;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.select_model_spec(&spec_for_click, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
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
                            .child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                    .text_size(px(10.0))
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .child(ctx_label),
                            )
                            .when(selected, |right| {
                                right.child(lucide_icon(Icon::Check, 13.0, tokens.accent))
                            }),
                    ),
            );
        }
    }

    let effort_footer = render_pill_effort_slider(
        app,
        &active_spec.supported_reasoning,
        display_reasoning,
        tokens,
        cx,
    );

    div()
        .id("model-selector-popover")
        .occlude()
        .absolute()
        .bottom(px(36.0))
        .left(px(0.0))
        .w(px(316.0))
        .rounded_2xl()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(popover_bg))
        .shadow_lg()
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
        .child(list)
        .when(!any_connected, |card| {
            card.child(
                div()
                    .mx_2()
                    .mb_1p5()
                    .px_2p5()
                    .py_1p5()
                    .rounded_xl()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child("No providers connected"),
                    )
                    .child(
                        div()
                            .id("open-models-settings-btn")
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.accent_soft)))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.accent))
                            .child("Models & Keys")
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.state.model_menu_open = false;
                                app.state.model_search_query.clear();
                                app.open_settings(SettingsSection::Models, cx);
                            })),
                    ),
            )
        })
        .when(streaming, |card| {
            card.child(
                div()
                    .mx_2()
                    .mb_1p5()
                    .px_2p5()
                    .py_1()
                    .rounded_lg()
                    .bg(ThemeTokens::color(tokens.bg_surface))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child("Wait for current turn to finish"),
            )
        })
        .child(effort_footer)
        .with_animation(
            "model-popover-enter",
            Animation::new(dur).with_easing(ease_out_cubic),
            |el, delta| el.opacity(delta).bottom(px(24.0 + delta * 12.0)),
        )
}

/// Floating HeroUI Pro `ModelSelector.Detail` card rendered beside the popover on row hover.
fn render_model_detail_card(
    spec: &ModelSpec,
    theme_mode: crate::theme::ThemeMode,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let brand_color = provider_brand_color(spec.provider, theme_mode);

    let rating_dots =
        |score: u8| {
            let mut row = div().flex().items_center().gap(px(3.0));
            for i in 1..=5u8 {
                let filled = i <= score;
                row = row.child(div().size(px(6.0)).rounded_full().bg(ThemeTokens::color(
                    if filled {
                        tokens.accent
                    } else {
                        tokens.bg_pill
                    },
                )));
            }
            row
        };

    div()
        .id("model-detail-card")
        .occlude()
        .absolute()
        .bottom(px(36.0))
        .left(px(326.0))
        .w(px(220.0))
        .p_3()
        .rounded_2xl()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_lg()
        .flex()
        .flex_col()
        .gap_2p5()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(provider_logo(spec.provider, 15.0, brand_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(sanitize_single_line(&spec.display_name)),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(sanitize_single_line(&spec.description)),
        )
        .child(
            div()
                .pt_1p5()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Speed"),
                        )
                        .child(rating_dots(spec.speed)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Intelligence"),
                        )
                        .child(rating_dots(spec.intelligence)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Context"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(spec.context_window_label()),
                        ),
                ),
        )
}

/// HeroUI Pro-inspired pill Effort slider: thick rounded pill track, concentric
/// pill fill with thermal tone progression, subtle vertical level ticks,
/// concentric rounded pill thumb (no pulsing dot), and "Faster" / "Smarter" ends.
fn render_pill_effort_slider(
    app: &ZealGuiApp,
    stops: &[ReasoningLevel],
    display_level: Option<ReasoningLevel>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let theme_mode = app.state.theme_mode;
    let streaming = app.state.streaming;
    let popover_bg = tokens.popover_bg();

    if stops.len() < 2 {
        return div()
            .w_full()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .bg(ThemeTokens::color(tokens.bg_surface))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child("Effort"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child("Standard"),
            )
            .into_any_element();
    }

    let thumb_frac = app.reasoning_thumb_fraction.clamp(0.0, 1.0);
    let active_lvl = display_level.unwrap_or(stops[0]);
    let live_color = thermal_color_at_fraction(stops, thumb_frac, theme_mode, tokens);
    let label_color = thermal_reasoning_color(active_lvl, theme_mode, tokens);
    let stops_for_canvas = stops.to_vec();
    let bounds_slot = app.reasoning_slider_bounds.clone();
    let tokens_copy = *tokens;

    div()
        .w_full()
        .px_3()
        .pt_2p5()
        .pb_2p5()
        .border_t_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .when(streaming, |el| el.opacity(0.55))
        .flex()
        .flex_col()
        .gap_1p5()
        // Header row: "Effort" on left, thermal-tinted level name on right
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Effort"),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(label_color))
                        .child(active_lvl.label()),
                ),
        )
        // Thick rounded pill slider track with concentric pill fill, ticks, and pill thumb
        .child(
            div()
                .id("reasoning-pill-track")
                .when(!streaming, |el| el.cursor_pointer())
                .w_full()
                .h(px(24.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        if app.state.streaming {
                            return;
                        }
                        let spec = app.state.active_model_spec();
                        if spec.supported_reasoning.len() < 2 {
                            return;
                        }
                        if let Some(bounds) = *app.reasoning_slider_bounds.borrow() {
                            let frac = slider_fraction_from_x(
                                f32::from(ev.position.x),
                                f32::from(bounds.origin.x),
                                f32::from(bounds.size.width),
                                7.0,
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
                            const TRACK_H: f32 = 18.0;
                            const THUMB_W: f32 = 10.0;
                            const THUMB_H: f32 = 14.0;
                            const INSET: f32 = 2.0;

                            let track_left = f32::from(bounds.origin.x);
                            let track_w = f32::from(bounds.size.width).max(TRACK_H);
                            let cy =
                                f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                            let track_top = cy - TRACK_H * 0.5;
                            let track_r = TRACK_H * 0.5;

                            // Rail travel bounds for the pill thumb inside the track
                            let rail_left = track_left + INSET + THUMB_W * 0.5;
                            let rail_w = (track_w - 2.0 * INSET - THUMB_W).max(1.0);
                            let thumb_cx = rail_left + rail_w * thumb_frac;

                            // Subtle static outer glow around the pill track at High / XHigh (no pulsing!)
                            let intensity = active_lvl.thermal_intensity();
                            if intensity >= 0.72 {
                                let glow_alpha = if intensity >= 0.92 { 0.22 } else { 0.12 };
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(track_left - 2.0), px(track_top - 2.0)),
                                        size(px(track_w + 4.0), px(TRACK_H + 4.0)),
                                    ),
                                    Corners::all(px(track_r + 2.0)),
                                    ThemeTokens::color(with_packed_alpha(live_color, glow_alpha)),
                                    Edges::default(),
                                    ThemeTokens::color(0x0000_0000),
                                    gpui::BorderStyle::Solid,
                                ));
                            }

                            // 1. Recessed rounded pill track
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(track_left), px(track_top)),
                                    size(px(track_w), px(TRACK_H)),
                                ),
                                Corners::all(px(track_r)),
                                ThemeTokens::color(tokens_copy.bg_pill),
                                Edges::all(px(1.0)),
                                ThemeTokens::color(tokens_copy.border_hairline),
                                gpui::BorderStyle::Solid,
                            ));

                            // 2. Concentric rounded pill fill reaching from track start past the thumb
                            let fill_right =
                                (thumb_cx + THUMB_W * 0.5 + INSET).min(track_left + track_w);
                            let fill_w = (fill_right - track_left).max(TRACK_H);
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(track_left), px(track_top)),
                                    size(px(fill_w), px(TRACK_H)),
                                ),
                                Corners::all(px(track_r)),
                                ThemeTokens::color(live_color),
                                Edges::default(),
                                ThemeTokens::color(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));

                            // 3. Subtle 2x4 vertical level ticks along the pill rail
                            for i in 0..stops_for_canvas.len() {
                                let sf = stop_fraction(i, stops_for_canvas.len());
                                let tx = rail_left + rail_w * sf;
                                // Skip tick hidden directly under the thumb
                                if (tx - thumb_cx).abs() < THUMB_W * 0.65 {
                                    continue;
                                }
                                let covered = tx < fill_right - 4.0;
                                let tick_col = if covered {
                                    with_packed_alpha(popover_bg, 0.45)
                                } else {
                                    with_packed_alpha(tokens_copy.text_muted, 0.45)
                                };
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(tx - 1.0), px(cy - 2.0)),
                                        size(px(2.0), px(4.0)),
                                    ),
                                    Corners::all(px(1.0)),
                                    ThemeTokens::color(tick_col),
                                    Edges::default(),
                                    ThemeTokens::color(0x0000_0000),
                                    gpui::BorderStyle::Solid,
                                ));
                            }

                            // 4. Concentric rounded pill thumb (no pulsing dot)
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(thumb_cx - THUMB_W * 0.5), px(cy - THUMB_H * 0.5)),
                                    size(px(THUMB_W), px(THUMB_H)),
                                ),
                                Corners::all(px(THUMB_W * 0.5)),
                                ThemeTokens::color(popover_bg),
                                Edges::default(),
                                ThemeTokens::color(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                        },
                    )
                    .size_full(),
                ),
        )
        // HeroUI Pro "Faster" / "Smarter" end labels (clickable to jump to min/max)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child({
                    let first = stops[0];
                    div()
                        .id("effort-end-faster")
                        .when(!streaming, |el| el.cursor_pointer())
                        .text_size(px(10.5))
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.commit_reasoning_level(Some(first), cx);
                        }))
                        .child("Faster")
                })
                .child({
                    let last = stops[stops.len() - 1];
                    div()
                        .id("effort-end-smarter")
                        .when(!streaming, |el| el.cursor_pointer())
                        .text_size(px(10.5))
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.commit_reasoning_level(Some(last), cx);
                        }))
                        .child("Smarter")
                }),
        )
        .into_any_element()
}

/// Renders a dynamic circular progress ring for the token context window:
/// green until the last 20% (`< 0.80`), yellow in the last 20% (`0.80..0.95`),
/// and red in the last 5% (`>= 0.95`).
fn render_context_ring(
    fill_fraction: f32,
    used_tokens: u64,
    window_tokens: u64,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let clamped = fill_fraction.clamp(0.0, 1.0);
    let track_color = ThemeTokens::color(tokens.bg_pill);
    let fill_color = ThemeTokens::color(context_ring_color(clamped, tokens));
    let pct = (clamped * 100.0).round() as u32;
    let tip = format!(
        "Context window: {pct}% ({} / {} tokens)",
        format_compact_number(used_tokens),
        format_compact_number(window_tokens)
    );

    div()
        .id("context-usage-ring")
        .w(px(18.0))
        .h(px(18.0))
        .flex_shrink_0()
        .tooltip(text_tooltip(tip, tokens))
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
