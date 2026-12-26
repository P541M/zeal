//! Unified custom titlebar with pane toggles, thread history nav, FTS5 search
//! popover, draggable session header, command palette trigger, and integrated
//! window controls.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::shortcuts::ShortcutAction;
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, caret_bar};
use gpui::{
    Animation, AnimationExt, Context, Decorations, IntoElement, ParentElement, Styled, Window,
    WindowControlArea, div, prelude::*, px, rgba,
};
use zeal_protocol::ClientCommand;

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

pub(crate) fn render_titlebar(
    app: &ZealGuiApp,
    window: &Window,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let can_back = !state.back_stack.is_empty();
    let can_forward = !state.forward_stack.is_empty();

    let repo_slug = state
        .workspace_info
        .as_ref()
        .map(|info| format!("{} @ {}", info.repo_name(), info.hostname))
        .unwrap_or_else(|| {
            std::path::Path::new(&state.workspace_root)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| state.workspace_root.clone())
        });

    let bar_height = if state.appearance.density.is_compact() {
        34.0
    } else {
        42.0
    };

    let is_maximized = window.is_maximized();
    let chrome = compute_chrome_layout(
        cfg!(target_os = "macos"),
        cfg!(target_os = "windows"),
        is_maximized,
        window.is_fullscreen(),
        matches!(window.window_decorations(), Decorations::Client { .. }),
    );

    div()
        .relative()
        .flex()
        .items_center()
        .h(px(bar_height))
        .pt(px(chrome.top_resize_inset_px))
        .pl(px(chrome.left_padding_px))
        .pr(px(chrome.right_padding_px))
        .bg(ThemeTokens::color(tokens.bg_surface))
        // Left cluster: PanelLeft, ArrowLeft, ArrowRight, Plus, Search
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap_1()
                .child(
                    title_icon_btn("toggle-left", Icon::PanelLeft, true, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.toggle_left_pane(cx);
                        }),
                    ),
                )
                .child(
                    title_icon_btn("nav-back", Icon::ArrowLeft, can_back, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.navigate_back(cx);
                        }),
                    ),
                )
                .child(
                    title_icon_btn("nav-forward", Icon::ArrowRight, can_forward, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.navigate_forward(cx);
                        }),
                    ),
                )
                .child(
                    title_icon_btn("new-chat", Icon::Plus, true, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.create_new_session(cx);
                        },
                    )),
                )
                .child(
                    title_icon_btn("toggle-search", Icon::Search, true, tokens).on_click(
                        cx.listener(|app, _ev, window, cx| {
                            app.focus_handle.focus(window);
                            app.state.toggle_search();
                            if app.state.search_open {
                                app.send(ClientCommand::SearchSessions {
                                    query: app.state.search_query.clone(),
                                    limit: 15,
                                });
                            }
                            cx.notify();
                        }),
                    ),
                ),
        )
        // Center drag region: session title + backend badge + repo @ host.
        // Spans all free horizontal space so dragging and double-click maximize
        // work anywhere between the left and right button clusters.
        .child(
            div()
                .id("titlebar-drag-region")
                .window_control_area(WindowControlArea::Drag)
                .flex_1()
                .h_full()
                .min_w_0()
                .px_3()
                .flex()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(sanitize_single_line(&state.session_title)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(state.active_backend.as_str().to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .truncate()
                        .child(sanitize_single_line(&repo_slug)),
                ),
        )
        // Right cluster: Command Palette trigger + PanelRight toggle
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap_1p5()
                .child(
                    div()
                        .id("open-palette-btn")
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(state.shortcuts.label(ShortcutAction::Palette))
                        .on_click(cx.listener(|app, _ev, window, cx| {
                            app.focus_handle.focus(window);
                            app.toggle_palette(cx);
                        })),
                )
                .child(
                    title_icon_btn("toggle-right", Icon::PanelRight, true, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.toggle_right_pane(cx);
                        }),
                    ),
                ),
        )
        // Integrated OS window controls (Windows & Linux client-side decorations).
        .when(chrome.show_window_controls, |el| {
            el.child(render_window_controls(is_maximized, tokens))
        })
        .when(state.search_open, |el| {
            el.child(render_search_popover(app, bar_height, tokens, cx))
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
        .rounded_md()
        .flex()
        .items_center()
        .justify_center()
        .hover(|s| {
            if enabled {
                s.bg(ThemeTokens::color(tokens.bg_pill))
            } else {
                s
            }
        })
        .child(lucide_icon(icon, 15.0, icon_color))
}

fn render_search_popover(
    app: &ZealGuiApp,
    bar_height: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let query_display = if app.state.search_query.is_empty() {
        "Type to search threads...".to_string()
    } else {
        app.state.search_query.clone()
    };

    let mut list = div().flex().flex_col().gap_1().mt_2();
    if app.state.search_results.is_empty() {
        list = list.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .py_2()
                .child("No matching threads"),
        );
    } else {
        for (idx, item) in app.state.search_results.iter().enumerate() {
            let sid = item.session_id.clone();
            let selected = idx == app.state.search_selected;
            list = list.child(
                div()
                    .id(("search-row", idx))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .bg(ThemeTokens::color(if selected {
                        tokens.accent_soft
                    } else {
                        tokens.bg_surface
                    }))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.switch_to_session(sid.clone(), cx);
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(sanitize_single_line(&item.title)),
                    )
                    .when(!item.snippet.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .truncate()
                                .child(sanitize_single_line(&item.snippet)),
                        )
                    }),
            );
        }
    }

    let dur = popup_duration(app.state.appearance.reduced_motion);
    let base_top = bar_height + 4.0;

    div()
        .occlude()
        .absolute()
        .top(px(base_top))
        .left(px(12.0))
        .w(px(380.0))
        .p_3()
        .rounded_2xl()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_lg()
        .child(
            div()
                .px_2()
                .py_1p5()
                .rounded_lg()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.bg_surface))
                .flex()
                .items_center()
                .text_xs()
                .text_color(ThemeTokens::color(if app.state.search_query.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .when(app.state.search_query.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                        .child(query_display.clone())
                })
                .when(!app.state.search_query.is_empty(), |row| {
                    row.child(query_display)
                        .child(caret_bar(app.caret_visible, 13.0, tokens))
                }),
        )
        .child(list)
        .with_animation(
            "search-popover-enter",
            Animation::new(dur).with_easing(ease_out_cubic),
            move |el, delta| el.opacity(delta).top(px(base_top - (1.0 - delta) * 6.0)),
        )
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
}
