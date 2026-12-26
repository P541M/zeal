//! Minimal titlebar with pane toggles, thread history nav, FTS5 search popover,
//! active session slug, and Light/Dark + Solid/Frosted surface toggles.

use crate::actions::sanitize_single_line;
use crate::shortcuts::ShortcutAction;
use crate::theme::{SurfaceStyle, ThemeMode, ThemeTokens};
use crate::views::ZealGuiApp;
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::ClientCommand;

pub(crate) fn render_titlebar(
    app: &ZealGuiApp,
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

    let mode_label = match state.theme_mode {
        ThemeMode::Light => "Light",
        ThemeMode::Dark => "Dark",
    };
    let surface_label = match state.surface_style {
        SurfaceStyle::Solid => "Solid",
        SurfaceStyle::Frosted => "Frosted",
    };

    let bar_height = if state.appearance.density.is_compact() {
        34.0
    } else {
        42.0
    };

    div()
        .relative()
        .flex()
        .items_center()
        .justify_between()
        .h(px(bar_height))
        .px_3()
        .border_b_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        // Left cluster: [◧] ← → + 🔍
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    title_btn("toggle-left", "◧", true, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.toggle_left_pane(cx);
                        },
                    )),
                )
                .child(
                    title_btn("nav-back", "←", can_back, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.navigate_back(cx);
                        },
                    )),
                )
                .child(
                    title_btn("nav-forward", "→", can_forward, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.navigate_forward(cx);
                        },
                    )),
                )
                .child(
                    title_btn("new-chat", "+", true, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.create_new_session(cx);
                        },
                    )),
                )
                .child(
                    title_btn("toggle-search", "🔍", true, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.state.toggle_search();
                            if app.state.search_open {
                                app.send(ClientCommand::SearchSessions {
                                    query: app.state.search_query.clone(),
                                    limit: 15,
                                });
                            }
                            cx.notify();
                        },
                    )),
                ),
        )
        // Center cluster: session title + backend badge + repo @ host
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(sanitize_single_line(&state.session_title)),
                )
                .child(
                    div()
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
                        .child(sanitize_single_line(&repo_slug)),
                ),
        )
        // Right cluster: Palette, Focus Mode, Theme/Surface pills + [◨]
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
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
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.toggle_palette(cx);
                        })),
                )
                .child(
                    div()
                        .id("toggle-focus-btn")
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(if state.is_focus_mode() {
                            tokens.accent_soft
                        } else {
                            tokens.bg_pill
                        }))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Focus")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.toggle_focus_mode(cx);
                        })),
                )
                .child(
                    div()
                        .id("toggle-theme")
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(mode_label)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.toggle_theme_mode(cx);
                        })),
                )
                .child(
                    div()
                        .id("toggle-surface")
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(surface_label)
                        .on_click(cx.listener(|app, _ev, window, cx| {
                            app.toggle_surface_style(window, cx);
                        })),
                )
                .child(
                    title_btn("toggle-right", "◨", true, tokens).on_click(cx.listener(
                        |app, _ev, _w, cx| {
                            app.toggle_right_pane(cx);
                        },
                    )),
                ),
        )
        .when(state.search_open, |el| {
            el.child(render_search_popover(app, tokens, cx))
        })
}

fn title_btn(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .when(enabled, |el| el.cursor_pointer())
        .px_2()
        .py_1()
        .rounded_md()
        .text_xs()
        .text_color(ThemeTokens::color(if enabled {
            tokens.text_secondary
        } else {
            tokens.text_muted
        }))
        .hover(|s| {
            if enabled {
                s.bg(ThemeTokens::color(tokens.bg_pill))
            } else {
                s
            }
        })
        .child(label)
}

fn render_search_popover(
    app: &ZealGuiApp,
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

    div()
        .occlude()
        .absolute()
        .top(px(46.0))
        .left(px(12.0))
        .w(px(380.0))
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
        .child(
            div()
                .px_2()
                .py_1p5()
                .rounded_md()
                .border_1()
                .border_color(ThemeTokens::color(tokens.accent))
                .bg(ThemeTokens::color(tokens.bg_surface))
                .text_xs()
                .text_color(ThemeTokens::color(if app.state.search_query.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .child(query_display),
        )
        .child(list)
}
