//! Multi-line composer with `@` mention popover, `/` slash hint popover,
//! backend/model badge, Local/Worktree toggle, Git branch badge, dedicated
//! Autonomy / Workspace Trust popover selector, and dynamic circular context
//! window ring.

use crate::actions::{KeyTarget, sanitize_single_line};
use crate::anim::{
    MODEL_POPUP_DURATION, context_ring_color, ease_out_cubic, nearest_stop_index, popup_duration,
    slider_fraction_from_x, stop_fraction, thermal_color_at_fraction, thermal_reasoning_color,
    thermal_signal_bar, with_packed_alpha,
};
use crate::icons::{Icon, lucide_icon, provider_brand_color, provider_logo};
use crate::models::{ReasoningLevel, filter_provider_groups, has_any_connected_provider};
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
                                            app.model_selected_provider =
                                                Some(app.state.active_model_spec().provider);
                                            app.state.autonomy_menu_open = false;
                                            app.state.slash_open = false;
                                            app.state.mention_suggestions.clear();
                                        } else {
                                            app.reasoning_dragging = false;
                                            app.reasoning_drag_fraction = None;
                                            app.reasoning_drag_preview_level = None;
                                            app.reasoning_hover_stop = None;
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
    let search_query = state.model_search_query.trim();
    let is_searching = !search_query.is_empty();
    let filtered_groups = if is_searching {
        filter_provider_groups(&all_groups, search_query)
    } else {
        Vec::new()
    };
    let active_spec = state.active_model_spec();
    let active_reasoning = state.active_reasoning_level();
    let hover_preview_level = app
        .reasoning_hover_stop
        .and_then(|idx| active_spec.supported_reasoning.get(idx).copied());
    let display_reasoning = app
        .reasoning_drag_preview_level
        .or(hover_preview_level)
        .or(active_reasoning);
    let any_connected =
        has_any_connected_provider(&state.settings.provider_keys, &state.available_backends);
    let streaming = state.streaming;
    let popover_bg = tokens.popover_bg();
    let search_focused = state.key_target() == KeyTarget::ModelSearch;

    // Resolve which provider tab is active in the left rail (defaults to the active model's provider).
    let selected_provider = app
        .model_selected_provider
        .filter(|brand| all_groups.iter().any(|g| g.brand == *brand))
        .or_else(|| {
            all_groups
                .iter()
                .find(|g| g.brand == active_spec.provider)
                .map(|g| g.brand)
        })
        .or_else(|| all_groups.first().map(|g| g.brand));

    // Top slim search bar
    let search_bar =
        div()
            .w_full()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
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
                    .text_color(ThemeTokens::color(if state.model_search_query.is_empty() {
                        tokens.text_muted
                    } else {
                        tokens.text_primary
                    }))
                    .when(
                        search_focused && state.model_search_query.is_empty(),
                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                    )
                    .child(div().min_w_0().truncate().child(
                        if state.model_search_query.is_empty() {
                            "Search models or providers…".to_string()
                        } else {
                            sanitize_single_line(&state.model_search_query)
                        },
                    ))
                    .when(
                        search_focused && !state.model_search_query.is_empty(),
                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                    ),
            )
            .when(!state.model_search_query.is_empty(), |bar| {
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
            });

    // Main body: either two-column split (PROVIDERS | MODELS) or unified search results
    let body = if is_searching {
        let mut results = div()
            .id("model-search-results")
            .w_full()
            .max_h(px(236.0))
            .overflow_y_scroll()
            .px_2()
            .py_2()
            .flex()
            .flex_col()
            .gap_1();

        if filtered_groups.is_empty() {
            results = results.child(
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
        } else {
            let mut row_uid = 0usize;
            for group in &filtered_groups {
                let brand_color = provider_brand_color(group.brand, theme_mode);
                for spec in &group.models {
                    let selected = spec.backend == active_spec.backend
                        && spec.id == active_spec.id
                        && spec.acp_agent == active_spec.acp_agent;
                    let spec_for_click = spec.clone();
                    let ctx_label = spec.context_window_label();
                    let id_idx = row_uid;
                    row_uid += 1;

                    results = results.child(
                        div()
                            .id(("model-search-opt", id_idx))
                            .when(!streaming, |el| el.cursor_pointer())
                            .when(streaming, |el| el.opacity(0.55))
                            .px_2p5()
                            .py_1p5()
                            .rounded_xl()
                            .border_1()
                            .border_color(ThemeTokens::color(if selected {
                                tokens.border_hairline
                            } else {
                                0x0000_0000
                            }))
                            .bg(ThemeTokens::color(if selected {
                                tokens.bg_pill
                            } else {
                                0x0000_0000
                            }))
                            .when(!streaming, |el| {
                                el.hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.select_model_spec(&spec_for_click, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(provider_logo(group.brand, 13.0, brand_color))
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
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(group.brand.label()),
                                    )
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
        }
        results.into_any_element()
    } else {
        // Left rail: connected providers
        let mut provider_rail = div()
            .w(px(144.0))
            .flex_shrink_0()
            .border_r_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .bg(ThemeTokens::color(tokens.bg_surface))
            .px_1p5()
            .py_2()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child("PROVIDERS"),
            );

        for (p_idx, group) in all_groups.iter().enumerate() {
            let brand = group.brand;
            let is_selected_tab = selected_provider == Some(brand);
            let owns_active = active_spec.provider == brand;
            let brand_color = provider_brand_color(brand, theme_mode);
            let logo_color = if is_selected_tab || owns_active {
                brand_color
            } else {
                tokens.text_muted
            };

            provider_rail = provider_rail.child(
                div()
                    .id(("provider-tab", p_idx))
                    .cursor_pointer()
                    .relative()
                    .px_2()
                    .py_1p5()
                    .rounded_lg()
                    .bg(ThemeTokens::color(if is_selected_tab {
                        tokens.bg_pill
                    } else {
                        0x0000_0000
                    }))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.model_selected_provider = Some(brand);
                        cx.notify();
                    }))
                    .when(is_selected_tab, |row| {
                        row.child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .top(px(5.0))
                                .bottom(px(5.0))
                                .w(px(2.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(brand_color)),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(provider_logo(brand, 13.0, logo_color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(if is_selected_tab {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(ThemeTokens::color(if is_selected_tab {
                                        tokens.text_primary
                                    } else {
                                        tokens.text_secondary
                                    }))
                                    .truncate()
                                    .child(brand.label()),
                            ),
                    )
                    .when(owns_active, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .size(px(5.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(brand_color)),
                        )
                    }),
            );
        }

        // Right pane: models for the selected provider
        let selected_group =
            selected_provider.and_then(|brand| all_groups.iter().find(|g| g.brand == brand));

        let mut models_pane = div().flex_1().min_w_0().flex().flex_col().child(
            div()
                .px_3()
                .pt_2()
                .pb_1()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("MODELS"),
                )
                .when_some(selected_group, |hdr, g| {
                    hdr.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child(format!("{}", g.models.len())),
                    )
                }),
        );

        let mut model_list = div()
            .id("model-selector-list")
            .max_h(px(212.0))
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .flex()
            .flex_col()
            .gap_0p5();

        if let Some(group) = selected_group {
            for (m_idx, spec) in group.models.iter().enumerate() {
                let selected = spec.backend == active_spec.backend
                    && spec.id == active_spec.id
                    && spec.acp_agent == active_spec.acp_agent;
                let spec_for_click = spec.clone();
                let ctx_label = spec.context_window_label();

                model_list = model_list.child(
                    div()
                        .id(("model-opt", m_idx))
                        .when(!streaming, |el| el.cursor_pointer())
                        .when(streaming, |el| el.opacity(0.55))
                        .px_2p5()
                        .py_1p5()
                        .rounded_xl()
                        .border_1()
                        .border_color(ThemeTokens::color(if selected {
                            tokens.border_hairline
                        } else {
                            0x0000_0000
                        }))
                        .bg(ThemeTokens::color(if selected {
                            tokens.bg_pill
                        } else {
                            0x0000_0000
                        }))
                        .when(!streaming, |el| {
                            el.hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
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

        models_pane = models_pane.child(model_list);

        div()
            .w_full()
            .min_h(px(172.0))
            .flex()
            .child(provider_rail)
            .child(models_pane)
            .into_any_element()
    };

    let effort_footer =
        render_thermal_matrix_slider(app, &active_spec, display_reasoning, tokens, cx);

    div()
        .id("model-selector-popover")
        .occlude()
        .absolute()
        .bottom(px(36.0))
        .left(px(0.0))
        .w(px(436.0))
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
        .child(body)
        .when(!any_connected, |card| {
            card.child(
                div()
                    .mx_2p5()
                    .my_1p5()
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
                    .mx_2p5()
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

/// Zeal's signature Thermal Signal-Matrix reasoning slider:
/// recessed instrument groove with animated harmonic micro-bars that build in
/// height, density, and thermal color from left to right, ghost hover preview,
/// crisp stop notches, machined framed thumb with a luminous center filament,
/// and clickable stop labels below.
fn render_thermal_matrix_slider(
    app: &ZealGuiApp,
    active_spec: &crate::models::ModelSpec,
    display_level: Option<ReasoningLevel>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let stops = &active_spec.supported_reasoning;
    let theme_mode = app.state.theme_mode;
    let streaming = app.state.streaming;
    let brand_color = provider_brand_color(active_spec.provider, theme_mode);

    if stops.len() < 2 {
        return div()
            .w_full()
            .px_3p5()
            .py_2p5()
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .bg(ThemeTokens::color(tokens.bg_surface))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child("REASONING"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("Standard"),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .bg(ThemeTokens::color(tokens.bg_pill))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(provider_logo(active_spec.provider, 11.0, brand_color))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child(sanitize_single_line(&active_spec.display_name)),
                    ),
            )
            .into_any_element();
    }

    let thumb_frac = app.reasoning_thumb_fraction.clamp(0.0, 1.0);
    let active_lvl = display_level.unwrap_or(stops[0]);
    let live_color = thermal_color_at_fraction(stops, thumb_frac, theme_mode, tokens);
    let label_color = if active_lvl == ReasoningLevel::Off {
        tokens.text_primary
    } else {
        thermal_reasoning_color(active_lvl, theme_mode, tokens)
    };
    let intensity = active_lvl.thermal_intensity();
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
    let cap_bg = match theme_mode {
        crate::theme::ThemeMode::Dark => tokens.bg_surface_elevated,
        crate::theme::ThemeMode::Light => tokens.bg_canvas,
    };

    // Clickable stop tick labels aligned under the groove
    let mut stop_labels = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .px_0p5();
    for (idx, &stop) in stops.iter().enumerate() {
        let is_active = stop == active_lvl;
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
                .px_1()
                .py(px(1.0))
                .rounded_md()
                .text_size(px(10.5))
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(ThemeTokens::color(stop_col))
                .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.commit_reasoning_level(Some(stop), cx);
                }))
                .child(stop.tick_label()),
        );
    }

    div()
        .w_full()
        .px_3p5()
        .pt_2p5()
        .pb_2p5()
        .border_t_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .when(streaming, |el| el.opacity(0.55))
        .flex()
        .flex_col()
        .gap_2()
        // Header row: stacked REASONING + active level name on left, active model badge on right
        .child(
            div()
                .w_full()
                .flex()
                .items_end()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("REASONING"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(label_color))
                                .child(active_lvl.label()),
                        ),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_hairline))
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(provider_logo(active_spec.provider, 11.0, brand_color))
                        .child(
                            div()
                                .max_w(px(160.0))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .truncate()
                                .child(sanitize_single_line(&active_spec.display_name)),
                        ),
                ),
        )
        // Recessed Thermal Signal-Matrix Groove
        .child(
            div()
                .id("reasoning-matrix-track")
                .when(!streaming, |el| el.cursor_pointer())
                .w_full()
                .h(px(30.0))
                .on_hover(cx.listener(|app, hovered: &bool, _w, cx| {
                    if !*hovered && app.reasoning_hover_stop.take().is_some() {
                        cx.notify();
                    }
                }))
                .on_mouse_move(cx.listener(|app, ev: &MouseMoveEvent, _w, cx| {
                    if app.state.streaming || app.reasoning_dragging {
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
                            10.0,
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
                                10.0,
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
                            const GROOVE_H: f32 = 26.0;
                            const GROOVE_R: f32 = 8.0;
                            const INSET: f32 = 2.0;
                            const RAIL_PAD: f32 = 10.0;
                            const BAR_W: f32 = 3.0;
                            const BAR_PITCH: f32 = 5.0;

                            let thumb_w: f32 = if thumb_expanded { 18.0 } else { 16.0 };
                            let thumb_h: f32 = if thumb_expanded { 26.0 } else { 24.0 };

                            let left = f32::from(bounds.origin.x);
                            let width = f32::from(bounds.size.width).max(32.0);
                            let cy =
                                f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                            let groove_top = cy - GROOVE_H * 0.5;

                            let rail_left = left + RAIL_PAD;
                            let rail_w = (width - 2.0 * RAIL_PAD).max(1.0);
                            let thumb_cx = rail_left + rail_w * thumb_frac;

                            // 1. Recessed groove housing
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

                            // 2. Ghost hover preview fill when hovering a stop
                            if let Some(h_idx) = hover_stop {
                                let hf = stop_fraction(h_idx, stops_for_canvas.len());
                                let hover_x = rail_left + rail_w * hf;
                                let hover_color = thermal_color_at_fraction(
                                    &stops_for_canvas,
                                    hf,
                                    theme_mode,
                                    &tokens_copy,
                                );
                                let preview_w = (hover_x - (left + INSET)).max(0.0);
                                if preview_w > 2.0 {
                                    window.paint_quad(quad(
                                        Bounds::new(
                                            point(px(left + INSET), px(groove_top + INSET)),
                                            size(px(preview_w), px(GROOVE_H - 2.0 * INSET)),
                                        ),
                                        Corners::all(px(GROOVE_R - 2.0)),
                                        ThemeTokens::color(with_packed_alpha(hover_color, 0.11)),
                                        Edges::default(),
                                        ThemeTokens::color(0x0000_0000),
                                        gpui::BorderStyle::Solid,
                                    ));
                                }
                            }

                            // 3. Active thermal wash + subtle inner rim up to the thumb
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
                                        if intensity <= 0.05 { 0.06 } else { 0.12 },
                                    )),
                                    Edges::all(px(1.0)),
                                    ThemeTokens::color(with_packed_alpha(
                                        live_color,
                                        if intensity <= 0.05 { 0.18 } else { 0.36 },
                                    )),
                                    gpui::BorderStyle::Solid,
                                ));
                            }

                            // 4. Zeal's Thermal Signal-Matrix vertical micro-bars inside active fill
                            let bars_start = inner_left + 4.0;
                            let bars_end = (thumb_cx - thumb_w * 0.5 - 2.0).max(bars_start);
                            let max_bar_h = inner_h - 6.0;
                            let mut bx = bars_start;
                            let mut col = 0usize;
                            while bx + BAR_W <= bars_end {
                                let col_u = ((bx - rail_left) / rail_w).clamp(0.0, 1.0);
                                let (h_norm, alpha) =
                                    thermal_signal_bar(col, col_u, intensity, wave_phase);
                                let bar_h = (max_bar_h * h_norm).max(2.5);
                                let bar_col = thermal_color_at_fraction(
                                    &stops_for_canvas,
                                    col_u,
                                    theme_mode,
                                    &tokens_copy,
                                );
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(bx), px(cy - bar_h * 0.5)),
                                        size(px(BAR_W), px(bar_h)),
                                    ),
                                    Corners::all(px(1.5)),
                                    ThemeTokens::color(with_packed_alpha(bar_col, alpha)),
                                    Edges::default(),
                                    ThemeTokens::color(0x0000_0000),
                                    gpui::BorderStyle::Solid,
                                ));
                                bx += BAR_PITCH;
                                col += 1;
                            }

                            // 5. Recessed vertical stop notches at intermediate/uncovered stops
                            for i in 1..stops_for_canvas.len().saturating_sub(1) {
                                let sf = stop_fraction(i, stops_for_canvas.len());
                                let tx = rail_left + rail_w * sf;
                                if (tx - thumb_cx).abs() < thumb_w * 0.65 {
                                    continue;
                                }
                                let covered = tx < thumb_cx;
                                let tick_col = if covered {
                                    with_packed_alpha(tokens_copy.text_primary, 0.28)
                                } else {
                                    with_packed_alpha(tokens_copy.text_muted, 0.45)
                                };
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(tx - 1.0), px(cy - 3.0)),
                                        size(px(2.0), px(6.0)),
                                    ),
                                    Corners::all(px(1.0)),
                                    ThemeTokens::color(tick_col),
                                    Edges::default(),
                                    ThemeTokens::color(0x0000_0000),
                                    gpui::BorderStyle::Solid,
                                ));
                            }

                            // 6. Zeal Precision Machined Thumb (thermal bezel + dark inner cap + luminous center filament)
                            let tx = thumb_cx - thumb_w * 0.5;
                            let ty = cy - thumb_h * 0.5;
                            // Outer thermal bezel
                            window.paint_quad(quad(
                                Bounds::new(point(px(tx), px(ty)), size(px(thumb_w), px(thumb_h))),
                                Corners::all(px(6.0)),
                                ThemeTokens::color(live_color),
                                Edges::default(),
                                ThemeTokens::color(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                            // Recessed inner cap
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(tx + 2.0), px(ty + 2.0)),
                                    size(px(thumb_w - 4.0), px(thumb_h - 4.0)),
                                ),
                                Corners::all(px(4.0)),
                                ThemeTokens::color(cap_bg),
                                Edges::default(),
                                ThemeTokens::color(0x0000_0000),
                                gpui::BorderStyle::Solid,
                            ));
                            // Luminous center filament grip
                            let grip_color = if intensity <= 0.05 {
                                tokens_copy.text_secondary
                            } else {
                                live_color
                            };
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(thumb_cx - 1.0), px(cy - 5.0)),
                                    size(px(2.0), px(10.0)),
                                ),
                                Corners::all(px(1.0)),
                                ThemeTokens::color(grip_color),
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
