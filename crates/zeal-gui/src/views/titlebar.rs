//! Unified custom titlebar with pane toggles, thread history nav, FTS5 search
//! popover, draggable session header, command palette trigger, and integrated
//! window controls.

use crate::actions::{InputFocus, sanitize_single_line};
use crate::icons::{Icon, lucide_icon};
use crate::shortcuts::ShortcutAction;
use crate::state::ActivityStatusKind;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::activity;
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use crate::zeal_mark::ZealMark;
use gpui::{
    Context, Decorations, FontWeight, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    Styled, Window, WindowControlArea, canvas, div, prelude::*, px, rgba,
};

/// Horizontal padding on macOS to clear the native traffic lights when windowed.
const MACOS_TRAFFIC_LIGHT_INSET_PX: f32 = 76.0;
/// Top inset on windowed Windows so GPUI's `HTTOP` resize hit-test wins over
/// `WindowControlArea` hitboxes along the top window border.
const WINDOWS_TOP_RESIZE_INSET_PX: f32 = 4.0;
/// Compact hit width for each rounded-pill window control button.
const WINDOW_CONTROL_BUTTON_WIDTH_PX: f32 = 34.0;
/// Size of the inner rounded-square hover pill for minimize / maximize / close.
const WINDOW_CONTROL_PILL_SIZE_PX: f32 = 28.0;
/// Native Windows close button hover fill (`#E81123`).
const CLOSE_HOVER_BG: u32 = 0xE81123FF;
/// Pure white foreground for hovered close button.
const CLOSE_HOVER_FG: u32 = 0xFFFFFFFF;

/// Fixed icon used by the title-bar Activity trigger across all session states.
const ACTIVITY_TRIGGER_ICON: Icon = Icon::Activity;
/// Fixed square hit area (px) for the Activity trigger, matching `title_icon_btn`.
const ACTIVITY_TRIGGER_SIZE_PX: f32 = 27.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct ActivityTriggerSpec {
    icon: Icon,
    size_px: f32,
    icon_color: u32,
}

fn activity_trigger_spec(
    status_kind: ActivityStatusKind,
    trigger_active: bool,
    tokens: &ThemeTokens,
) -> ActivityTriggerSpec {
    let icon_color = match status_kind {
        ActivityStatusKind::WaitingApproval
        | ActivityStatusKind::Failed
        | ActivityStatusKind::Interrupted
        | ActivityStatusKind::Working => activity::status_color(status_kind, tokens),
        ActivityStatusKind::Cancelled | ActivityStatusKind::Idle => {
            if trigger_active {
                tokens.text_primary
            } else {
                tokens.text_secondary
            }
        }
    };
    ActivityTriggerSpec {
        icon: ACTIVITY_TRIGGER_ICON,
        size_px: ACTIVITY_TRIGGER_SIZE_PX,
        icon_color,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TitlebarChromeLayout {
    show_window_controls: bool,
    left_padding_px: f32,
    right_padding_px: f32,
    top_resize_inset_px: f32,
}

fn compute_chrome_layout(
    is_macos: bool,
    is_windows: bool,
    is_maximized: bool,
    is_fullscreen: bool,
    client_decorations: bool,
) -> TitlebarChromeLayout {
    let show_window_controls = !is_macos && (is_windows || client_decorations);
    let left_padding_px = if is_macos && !is_fullscreen {
        MACOS_TRAFFIC_LIGHT_INSET_PX
    } else {
        12.0
    };
    let right_padding_px = if show_window_controls { 0.0 } else { 12.0 };
    let top_resize_inset_px = if is_windows && !is_maximized && !is_fullscreen {
        WINDOWS_TOP_RESIZE_INSET_PX
    } else {
        0.0
    };
    TitlebarChromeLayout {
        show_window_controls,
        left_padding_px,
        right_padding_px,
        top_resize_inset_px,
    }
}

pub(crate) fn render_settings_exit_titlebar(
    window: &Window,
    density_compact: bool,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let bar_height = if density_compact { 34.0 } else { 38.0 };
    let is_maximized = window.is_maximized();
    let chrome = compute_chrome_layout(
        cfg!(target_os = "macos"),
        cfg!(target_os = "windows"),
        is_maximized,
        window.is_fullscreen(),
        matches!(window.window_decorations(), Decorations::Client { .. }),
    );
    div()
        .flex()
        .items_center()
        .h(px(bar_height))
        .pt(px(chrome.top_resize_inset_px))
        .pl(px(chrome.left_padding_px.max(12.)))
        .pr(px(chrome.right_padding_px))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(radius::CONTROL))
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(lucide_icon(Icon::ArrowLeft, 14., tokens.text_secondary))
                .child("Back to chats"),
        )
        .child(div().flex_1().h_full())
        .when(chrome.show_window_controls, |el| {
            el.child(render_window_controls(is_maximized, tokens))
        })
}

pub(crate) fn render_titlebar(
    app: &ZealGuiApp,
    window: &Window,
    chat_left_offset_px: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let can_back = !state.back_stack.is_empty();
    let can_forward = !state.forward_stack.is_empty();

    let has_workspace = state.has_workspace();
    let project_name = if !has_workspace {
        "Select a project".to_string()
    } else {
        state
            .workspace_info
            .as_ref()
            .map(|info| info.repo_name())
            .unwrap_or_else(|| {
                std::path::Path::new(&state.workspace_root)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| state.workspace_root.clone())
            })
    };

    let project_name = if has_workspace {
        state.shown_project(&state.workspace_root, &project_name)
    } else {
        project_name
    };

    let bar_height = if state.appearance.density.is_compact() {
        34.0
    } else {
        38.0
    };

    let is_maximized = window.is_maximized();
    let chrome = compute_chrome_layout(
        cfg!(target_os = "macos"),
        cfg!(target_os = "windows"),
        is_maximized,
        window.is_fullscreen(),
        matches!(window.window_decorations(), Decorations::Client { .. }),
    );

    if state.settings.open {
        return div()
            .flex()
            .items_center()
            .h(px(bar_height))
            .pt(px(chrome.top_resize_inset_px))
            .pl(px(chrome.left_padding_px.max(12.)))
            .pr(px(chrome.right_padding_px))
            .child(
                div()
                    .id("back-to-chats")
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .cursor_pointer()
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                    .text_size(px(font_size::BASE))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(lucide_icon(Icon::ArrowLeft, 14., tokens.text_secondary))
                    .child("Back to chats")
                    .on_click(cx.listener(|app, _, _, cx| app.request_close_settings(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .when(chrome.show_window_controls, |el| {
                el.child(render_window_controls(is_maximized, tokens))
            });
    }
    let left_slot_min_w = (chat_left_offset_px - chrome.left_padding_px).max(0.0);

    div()
        .relative()
        .flex()
        .items_center()
        .h(px(bar_height))
        .pt(px(chrome.top_resize_inset_px))
        .pl(px(chrome.left_padding_px))
        .pr(px(chrome.right_padding_px))
        // Left cluster aligned over the left sidebar so the breadcrumb starts
        // right at the beginning of the chat pane.
        .child(
            div()
                .flex()
                .items_center()
                .h_full()
                .flex_shrink_0()
                .min_w(px(left_slot_min_w))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            title_icon_btn("toggle-left", Icon::PanelLeft, true, tokens)
                                .tooltip(text_tooltip("Toggle sidebar", tokens))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.toggle_left_pane(cx);
                                })),
                        )
                        .child(
                            div()
                                .px_1()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .window_control_area(WindowControlArea::Drag)
                                .child(ZealMark::rest(17.0).foreground(tokens)),
                        )
                        .child(
                            title_icon_btn("nav-back", Icon::ArrowLeft, can_back, tokens)
                                .tooltip(text_tooltip("Previous chat", tokens))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.navigate_back(cx);
                                })),
                        )
                        .child(
                            title_icon_btn("nav-forward", Icon::ArrowRight, can_forward, tokens)
                                .tooltip(text_tooltip("Next chat", tokens))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.navigate_forward(cx);
                                })),
                        )
                        .child(
                            title_icon_btn("titlebar-search", Icon::Search, true, tokens)
                                .when(!state.palette.is_open(), |el| {
                                    el.tooltip(text_tooltip(
                                        format!(
                                            "Search ({})",
                                            state.shortcuts.label(ShortcutAction::Palette)
                                        ),
                                        tokens,
                                    ))
                                })
                                .on_click(cx.listener(|app, _ev, window, cx| {
                                    app.focus_handle.focus(window);
                                    app.toggle_palette(cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .min_w(px(8.0))
                        .window_control_area(WindowControlArea::Drag),
                ),
        )
        // Drag region starting at the left edge of the chat pane:
        // "project / thread title" (hover highlight + double-click inline rename).
        .child(
            div()
                .id("titlebar-drag-region")
                .flex_1()
                .h_full()
                .min_w_0()
                .pl_3()
                .pr_3()
                .flex()
                .items_center()
                .justify_start()
                .gap_1()
                .child(
                    div()
                        .h_full()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .flex_shrink_0()
                        .window_control_area(WindowControlArea::Drag)
                        .child(
                            div()
                                .id("titlebar-project")
                                .flex_shrink_0()
                                .max_w(px(200.0))
                                .truncate()
                                .text_size(px(font_size::BASE))
                                .text_color(ThemeTokens::color(if has_workspace {
                                    tokens.text_muted
                                } else {
                                    tokens.text_secondary
                                }))
                                .when(has_workspace, |el| {
                                    el.tooltip(text_tooltip(
                                        match &state.active_worktree_branch {
                                            Some(branch) => {
                                                format!(
                                                    "{} · {branch}",
                                                    state.shown_name(state.execution_directory())
                                                )
                                            }
                                            None => state.shown_name(state.execution_directory()),
                                        },
                                        tokens,
                                    ))
                                })
                                .child(sanitize_single_line(&project_name)),
                        )
                        .when(has_workspace, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(font_size::BASE))
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .child("/"),
                            )
                        }),
                )
                .when(has_workspace, |el| {
                    el.child({
                        let can_rename = state.active_session_id.is_some();
                        if state.titlebar_renaming && state.left_pane.renaming_session_id.is_some()
                        {
                            let draft = sanitize_single_line(&state.left_pane.rename_draft);
                            div()
                                .id("titlebar-rename-input")
                                .min_w(px(140.0))
                                .max_w(px(360.0))
                                .px_2()
                                .py_0p5()
                                .rounded(px(radius::CONTROL))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_focus))
                                .bg(ThemeTokens::color(tokens.surface_raised))
                                .flex()
                                .items_center()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(div().min_w_0().truncate().child(draft))
                                .child(caret_bar(app.caret_visible, 14.0, tokens))
                                .into_any_element()
                        } else {
                            let full_title = sanitize_single_line(&state.session_title);
                            let title_tooltip = if can_rename {
                                format!("{full_title} · Double-click to rename")
                            } else {
                                full_title.clone()
                            };
                            div()
                                .id("titlebar-chat-title")
                                .min_w_0()
                                .max_w(px(360.0))
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(radius::TRIGGER))
                                .when(!full_title.is_empty(), |el| {
                                    el.tooltip(text_tooltip(title_tooltip, tokens))
                                })
                                .when(can_rename, |el| {
                                    el.cursor_pointer()
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|app, ev: &MouseDownEvent, window, cx| {
                                                if ev.click_count == 2 {
                                                    cx.stop_propagation();
                                                    app.start_titlebar_rename(window, cx);
                                                }
                                            }),
                                        )
                                })
                                .when(!can_rename, |el| {
                                    el.window_control_area(WindowControlArea::Drag)
                                })
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child(full_title)
                                .into_any_element()
                        }
                    })
                })
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .min_w(px(16.0))
                        .window_control_area(WindowControlArea::Drag),
                ),
        )
        // Right cluster: fixed-size Activity icon trigger + PanelRight toggle
        .child({
            let (status_kind, _) = state.activity_status();
            let trigger_focused = state.input_focus == InputFocus::ActivityTrigger;
            let trigger_active = state.activity.is_expanded() || state.activity.pinned;
            let trigger_spec = activity_trigger_spec(status_kind, trigger_active, tokens);
            let trigger_tooltip = state.activity_trigger_label();

            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap_1()
                .child(
                    div()
                        .id("toggle-activity")
                        .cursor_pointer()
                        .size(px(trigger_spec.size_px))
                        .flex_shrink_0()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(if trigger_focused {
                            tokens.border_focus
                        } else {
                            0x0000_0000
                        }))
                        .when(trigger_active, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(text_tooltip(trigger_tooltip, tokens))
                        // Stop propagation on mouse-down so `zeal-root`'s outside-click
                        // handler does not dismiss Activity before `on_click` toggles it.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener(|app, _ev, window, cx| {
                            cx.stop_propagation();
                            app.focus_handle.focus(window);
                            app.toggle_activity(cx);
                        }))
                        .child(lucide_icon(
                            trigger_spec.icon,
                            15.0,
                            trigger_spec.icon_color,
                        )),
                )
                .child({
                    let right_active = state.right_pane_open || state.right_pane.tool_chooser.open;
                    let right_shortcut = state.shortcuts.label(ShortcutAction::RightPane);
                    let right_tooltip = if state.right_pane_open {
                        format!("Hide inspector pane ({right_shortcut})")
                    } else if state.right_pane.has_restorable_content()
                        || state.active_review().is_some()
                    {
                        format!("Show inspector pane ({right_shortcut})")
                    } else {
                        format!("Open tools ({right_shortcut})")
                    };
                    let trigger_bounds = app.right_pane_trigger_bounds.clone();
                    div()
                        .id("toggle-right")
                        .relative()
                        .cursor_pointer()
                        .size(px(ACTIVITY_TRIGGER_SIZE_PX))
                        .flex_shrink_0()
                        .rounded(px(radius::CONTROL))
                        .when(right_active, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!state.right_pane.tool_chooser.open, |el| {
                            el.tooltip(text_tooltip(right_tooltip, tokens))
                        })
                        // Stop propagation on mouse-down so `zeal-root`'s outside-click
                        // handler does not interfere before `on_click` toggles it.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener(|app, _ev, window, cx| {
                            cx.stop_propagation();
                            app.focus_handle.focus(window);
                            app.toggle_right_pane(cx);
                        }))
                        .child(lucide_icon(
                            Icon::PanelRight,
                            15.0,
                            if right_active {
                                tokens.text_primary
                            } else {
                                tokens.text_secondary
                            },
                        ))
                        .child(
                            canvas(
                                move |bounds, _w, _cx| {
                                    *trigger_bounds.borrow_mut() = Some(bounds);
                                },
                                |_, (), _, _| {},
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                        )
                })
        })
        // Integrated OS window controls (Windows & Linux client-side decorations).
        .when(chrome.show_window_controls, |el| {
            el.child(render_window_controls(is_maximized, tokens))
        })
}

fn render_window_controls(is_maximized: bool, tokens: &ThemeTokens) -> impl IntoElement {
    let hover_bg = ThemeTokens::color(tokens.bg_pill);
    let hover_fg = ThemeTokens::color(tokens.text_primary);

    let minimize_btn = div()
        .id("window-minimize")
        .group("window-min-btn")
        .window_control_area(WindowControlArea::Min)
        .h_full()
        .w(px(WINDOW_CONTROL_BUTTON_WIDTH_PX))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(WINDOW_CONTROL_PILL_SIZE_PX))
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .group_hover("window-min-btn", move |s| s.bg(hover_bg))
                .child(
                    lucide_icon(Icon::Minus, 14.0, tokens.text_secondary)
                        .group_hover("window-min-btn", move |s| s.text_color(hover_fg)),
                ),
        );

    let max_icon = if is_maximized {
        Icon::Copy
    } else {
        Icon::Square
    };
    let maximize_btn = div()
        .id("window-maximize")
        .group("window-max-btn")
        .window_control_area(WindowControlArea::Max)
        .h_full()
        .w(px(WINDOW_CONTROL_BUTTON_WIDTH_PX))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(WINDOW_CONTROL_PILL_SIZE_PX))
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .group_hover("window-max-btn", move |s| s.bg(hover_bg))
                .child(
                    lucide_icon(max_icon, 13.0, tokens.text_secondary)
                        .group_hover("window-max-btn", move |s| s.text_color(hover_fg)),
                ),
        );

    let close_btn = div()
        .id("window-close")
        .group("window-close-btn")
        .window_control_area(WindowControlArea::Close)
        .h_full()
        .w(px(WINDOW_CONTROL_BUTTON_WIDTH_PX))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(WINDOW_CONTROL_PILL_SIZE_PX))
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .group_hover("window-close-btn", |s| s.bg(rgba(CLOSE_HOVER_BG)))
                .child(
                    lucide_icon(Icon::X, 14.0, tokens.text_secondary)
                        .group_hover("window-close-btn", |s| s.text_color(rgba(CLOSE_HOVER_FG))),
                ),
        );

    // On Windows, GPUI's native WM_NCHITTEST + WM_NCLBUTTONUP handlers execute
    // minimize, maximize/restore (including Windows 11 Snap Layouts), and close
    // directly from WindowControlArea. On Linux client-side decorations, attach
    // explicit GPUI click handlers.
    #[cfg(not(target_os = "windows"))]
    let (minimize_btn, maximize_btn, close_btn) = (
        minimize_btn.cursor_pointer().on_click(|_ev, window, _cx| {
            window.minimize_window();
        }),
        maximize_btn.cursor_pointer().on_click(|_ev, window, _cx| {
            window.zoom_window();
        }),
        close_btn.cursor_pointer().on_click(|_ev, window, _cx| {
            window.remove_window();
        }),
    );

    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .h_full()
        .ml_1p5()
        .pr_1p5()
        .child(minimize_btn)
        .child(maximize_btn)
        .child(close_btn)
}

fn title_icon_btn(
    id: &'static str,
    icon: Icon,
    enabled: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let icon_color = if enabled {
        tokens.text_secondary
    } else {
        tokens.text_muted
    };
    div()
        .id(id)
        .when(enabled, |el| el.cursor_pointer())
        .p_1p5()
        .rounded(px(radius::CONTROL))
        .flex()
        .items_center()
        .justify_center()
        .hover(|s| {
            if enabled {
                s.bg(ThemeTokens::color(tokens.surface_subtle))
            } else {
                s
            }
        })
        .child(lucide_icon(icon, 15.0, icon_color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_shows_right_flush_window_controls_and_top_resize_inset() {
        let windowed = compute_chrome_layout(false, true, false, false, false);
        assert!(windowed.show_window_controls);
        assert_eq!(windowed.left_padding_px, 12.0);
        assert_eq!(windowed.right_padding_px, 0.0);
        assert_eq!(windowed.top_resize_inset_px, WINDOWS_TOP_RESIZE_INSET_PX);

        let maximized = compute_chrome_layout(false, true, true, false, false);
        assert!(maximized.show_window_controls);
        assert_eq!(maximized.top_resize_inset_px, 0.0);
    }

    #[test]
    fn macos_reserves_traffic_light_inset_only_when_windowed() {
        let windowed = compute_chrome_layout(true, false, false, false, false);
        assert!(!windowed.show_window_controls);
        assert_eq!(windowed.left_padding_px, MACOS_TRAFFIC_LIGHT_INSET_PX);
        assert_eq!(windowed.right_padding_px, 12.0);
        assert_eq!(windowed.top_resize_inset_px, 0.0);

        let fullscreen = compute_chrome_layout(true, false, false, true, false);
        assert!(!fullscreen.show_window_controls);
        assert_eq!(fullscreen.left_padding_px, 12.0);
        assert_eq!(fullscreen.right_padding_px, 12.0);
        assert_eq!(fullscreen.top_resize_inset_px, 0.0);
    }

    #[test]
    fn linux_shows_controls_only_for_client_decorations() {
        let server = compute_chrome_layout(false, false, false, false, false);
        assert!(!server.show_window_controls);
        assert_eq!(server.right_padding_px, 12.0);
        assert_eq!(server.top_resize_inset_px, 0.0);

        let client = compute_chrome_layout(false, false, false, false, true);
        assert!(client.show_window_controls);
        assert_eq!(client.right_padding_px, 0.0);
        assert_eq!(client.top_resize_inset_px, 0.0);
    }

    #[test]
    fn activity_trigger_keeps_fixed_icon_and_size_across_all_states() {
        let tokens = ThemeTokens::for_mode(
            crate::theme::ThemeMode::Dark,
            crate::theme::SurfaceStyle::Solid,
        );
        let all_states = [
            ActivityStatusKind::Idle,
            ActivityStatusKind::Working,
            ActivityStatusKind::WaitingApproval,
            ActivityStatusKind::Interrupted,
            ActivityStatusKind::Cancelled,
            ActivityStatusKind::Failed,
        ];
        for kind in all_states {
            for active in [false, true] {
                let spec = activity_trigger_spec(kind, active, &tokens);
                assert_eq!(spec.icon, Icon::Activity);
                assert_eq!(spec.size_px, ACTIVITY_TRIGGER_SIZE_PX);
            }
        }
    }
}
