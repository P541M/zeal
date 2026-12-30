//! Tabbed Right Pane: Side Chat, Diffs & Worktrees, Files viewer, Checkpoints
//! timeline, and Embedded PTY Terminal.

use crate::actions::{
    InputFocus, KeyTarget, PendingConfirmation, sanitize_single_line, sanitize_untrusted_text,
    term_color_packed,
};
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon, provider_logo};
use crate::models::ReasoningLevel;
use crate::right_pane::{
    BranchMenu, BranchMenuSide, ChangesList, ChangesViewState, DiffRow, FILES_DIVIDER_PX,
    FILES_MIN_TREE_PX, FILES_MIN_VIEWER_PX, FileRow, FileTreeRow, MAX_LISTED_ENTRIES,
    MAX_SIDE_COMBINED_CHARS, MAX_SIDE_QUOTE_CHARS, RightPaneTab, RightPaneTabEntry,
    SPLIT_GUTTER_PX, can_show_split, files_shows_tree_and_code, split_cell_widths,
    tab_strip_viewport_width, tool_min_width,
};
use crate::syntax::{SyntaxLang, highlight_code_line};
use crate::terminal_model::{TermColor, TerminalCell};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::browser::render_browser_tab;
use crate::views::{
    PaneResizeSide, TERM_PADDING_PX, ZealGuiApp, caret_bar, chat, composer, text_tooltip,
};
use crate::zeal_mark::ZealMark;
use gpui::{
    Animation, AnimationExt, BoxShadow, Context, CursorStyle, FontWeight, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, ScrollDelta, Styled, StyledText, canvas, deferred, div, point,
    prelude::*, px, rgba, uniform_list,
};
use zeal_protocol::{
    ChangeAttribution, ChangeFileKind, ChangeUnavailableReason, CheckoutMode, CheckpointKind,
    ClientCommand, DiffLineKind, ReviewSeverity,
};

/// Space at the left and right of code, and the border of the pane.
const CODE_ROW_PADDING: f32 = 17.0;
const LINE_NUMBER_WIDTH: f32 = 44.0;

struct RightPaneOptionMeta {
    tab: RightPaneTab,
    icon: Icon,
    launcher_label: &'static str,
    keycap: &'static str,
}

const RIGHT_PANE_OPTIONS: &[RightPaneOptionMeta] = &[
    RightPaneOptionMeta {
        tab: RightPaneTab::Diffs,
        icon: Icon::FileDiff,
        launcher_label: "Review",
        keycap: "1",
    },
    RightPaneOptionMeta {
        tab: RightPaneTab::Files,
        icon: Icon::File,
        launcher_label: "Files",
        keycap: "2",
    },
    RightPaneOptionMeta {
        tab: RightPaneTab::Terminal,
        icon: Icon::SquareTerminal,
        launcher_label: "Terminal",
        keycap: "3",
    },
    RightPaneOptionMeta {
        tab: RightPaneTab::Browser,
        icon: Icon::Globe,
        launcher_label: "Browser",
        keycap: "4",
    },
    RightPaneOptionMeta {
        tab: RightPaneTab::SideChat,
        icon: Icon::MessageSquarePlus,
        launcher_label: "Side Chat",
        keycap: "5",
    },
    RightPaneOptionMeta {
        tab: RightPaneTab::Checkpoints,
        icon: Icon::Clock,
        launcher_label: "History",
        keycap: "6",
    },
];

fn tab_meta(tab: RightPaneTab) -> &'static RightPaneOptionMeta {
    RIGHT_PANE_OPTIONS
        .iter()
        .find(|meta| meta.tab == tab)
        .unwrap_or(&RIGHT_PANE_OPTIONS[0])
}

fn tab_titles(app: &ZealGuiApp, entry: RightPaneTabEntry) -> (String, String) {
    app.state
        .right_pane
        .tab_titles(app.state.active_session_id.as_deref(), entry)
}

pub(crate) fn render_right_pane(
    app: &mut ZealGuiApp,
    width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    if app.state.active_review().is_some() {
        return div()
            .id("right-pane")
            .w(px(width))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(crate::views::pull_review::render_pull_review(
                app, width, tokens, cx,
            ))
            .into_any_element();
    }

    let tab_entries = app.state.right_pane.tab_entries.clone();
    let active_tab_id = app.state.right_pane.active_tab_id;
    let visible_tab = app.state.right_pane.visible_tab();
    let launcher_open = visible_tab.is_none();
    let (vis_left, vis_right) = app.state.right_pane.visible_pair(width);
    let has_tabs = !tab_entries.is_empty();
    let split_menu_open = app.state.right_pane.split_menu_open;
    let single_pref = app.state.right_pane.single_view_preference;

    let tab_bar = if has_tabs {
        let terminal_active = visible_tab == Some(RightPaneTab::Terminal);
        let term_running = terminal_active && app.is_shell_running();
        let strip_viewport = tab_strip_viewport_width(width, terminal_active);
        let estimated_widths: Vec<f32> = tab_entries
            .iter()
            .map(|e| {
                let len = tab_titles(app, *e).0.chars().count() as f32;
                (len * 7.2 + 52.0).clamp(100.0, 152.0)
            })
            .collect();
        app.state
            .right_pane
            .reveal_active_tab(strip_viewport, &estimated_widths, 4.0);
        let overflow_open = app.state.right_pane.tab_overflow_open;
        let overflow_selected = app.state.right_pane.tab_overflow_selected;

        let mut tabs_row = div()
            .id("right-tab-strip")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&app.tab_strip_scroll)
            .flex()
            .items_center()
            .gap_1();

        // Only when one of these changes, so the user can still scroll the strip. GPUI scrolls
        // with the previous frame's strip bounds, so a second frame is needed.
        if let Some(id) = active_tab_id
            && let Some(index) = tab_entries.iter().position(|e| e.id == id)
        {
            let key = (id, strip_viewport as u32);
            let again = app
                .tab_strip_revealed
                .is_some_and(|(id, width, _)| (id, width) == key);
            if !again || app.tab_strip_revealed.is_some_and(|(_, _, done)| !done) {
                app.tab_strip_revealed = Some((key.0, key.1, again));
                app.tab_strip_scroll.scroll_to_item(index);
                if !again {
                    let entity = cx.entity();
                    cx.defer(move |cx| entity.update(cx, |_, cx| cx.notify()));
                }
            }
        }

        for (idx, entry) in tab_entries.iter().copied().enumerate() {
            let meta = tab_meta(entry.kind);
            let (title, full_tip) = tab_titles(app, entry);
            let is_active = !launcher_open && active_tab_id == Some(entry.id);
            let is_partner = !launcher_open
                && !is_active
                && (vis_left == Some(entry.id) || vis_right == Some(entry.id));
            let icon_color = if is_active || is_partner {
                tokens.text_primary
            } else {
                tokens.text_muted
            };
            let tab_grp = format!("right-tab-grp-{idx}");
            let tab_id = entry.id;

            tabs_row = tabs_row.child(
                div()
                    .id(("right-tab", tab_id))
                    .group(tab_grp.clone())
                    .cursor_pointer()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .overflow_hidden()
                    .min_w(px(strip_viewport.clamp(76.0, 100.0)))
                    .max_w(px(152.0))
                    .h(px(28.0))
                    .px_2p5()
                    .rounded(px(radius::ROW))
                    .tooltip(text_tooltip(full_tip, tokens))
                    .when(is_active, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_subtle))
                            .border_b_2()
                            .border_color(ThemeTokens::color(tokens.accent))
                    })
                    .when(is_partner, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_row_hover))
                            .border_b_2()
                            .border_color(ThemeTokens::color(tokens.border_subtle))
                    })
                    .when(!is_active && !is_partner, |el| {
                        el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    })
                    .text_color(ThemeTokens::color(if is_active {
                        tokens.text_primary
                    } else {
                        tokens.text_secondary
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .child(lucide_icon(meta.icon, 13.0, icon_color)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(font_size::TRIGGER))
                                    .font_weight(if is_active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .id(("right-tab-close", tab_id))
                            .cursor_pointer()
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if is_active { 1.0 } else { 0.0 })
                            .group_hover(tab_grp, |s| s.opacity(1.0))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                            .tooltip(text_tooltip("Close tab", tokens))
                            .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.close_right_tab_id(tab_id, cx);
                            })),
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.activate_right_tab_id(tab_id, cx);
                    })),
            );
        }

        let plus_chooser_open = app.state.right_pane.tool_chooser.open
            && app.state.right_pane.tool_chooser.anchor
                == Some(crate::right_pane::ToolChooserAnchor::RightPanePlusButton);
        let plus_active = launcher_open || plus_chooser_open;
        let plus_bounds = app.right_pane_plus_bounds.clone();
        let new_tab_btn = div()
            .id("right-pane-new-tab-btn")
            .relative()
            .cursor_pointer()
            .w(px(26.0))
            .h(px(26.0))
            .flex_shrink_0()
            .rounded(px(radius::ROW))
            .when(plus_active, |el| {
                el.bg(ThemeTokens::color(tokens.surface_active_item))
            })
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(
                Icon::Plus,
                13.5,
                if plus_active {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                },
            ))
            .child(
                canvas(
                    move |bounds, _w, _cx| {
                        *plus_bounds.borrow_mut() = Some(bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .when(!plus_chooser_open, |el| {
                el.tooltip(text_tooltip("Open tool tab", tokens))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(|app, _ev, _w, cx| {
                cx.stop_propagation();
                app.toggle_right_plus_chooser(cx);
            }));

        let overflow_btn = div()
            .id("right-pane-overflow-btn")
            .cursor_pointer()
            .w(px(26.0))
            .h(px(26.0))
            .flex_shrink_0()
            .rounded(px(radius::ROW))
            .when(overflow_open, |el| {
                el.bg(ThemeTokens::color(tokens.surface_active_item))
            })
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(
                Icon::ChevronDown,
                13.5,
                if overflow_open {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                },
            ))
            .tooltip(text_tooltip("All open tabs", tokens))
            .on_click(cx.listener(|app, _ev, _w, cx| {
                cx.stop_propagation();
                let _ = app.state.dismiss_transient_activity();
                app.state.right_pane.toggle_tab_overflow();
                cx.notify();
            }));

        let overflow_menu = if overflow_open {
            let mut menu = div()
                .id("right-pane-overflow-menu")
                .absolute()
                .top(px(38.0))
                .right(px(8.0))
                .w(px(220.0))
                .p_1p5()
                .rounded(px(radius::POPOVER))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.surface_raised))
                .shadow(vec![BoxShadow {
                    color: rgba(0x0000_0040).into(),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(24.0),
                    spread_radius: px(0.0),
                }])
                .flex()
                .flex_col()
                .gap_0p5();
            for (idx, entry) in tab_entries.iter().copied().enumerate() {
                let tid = entry.id;
                let (label, full_tip) = tab_titles(app, entry);
                let is_active = !launcher_open && active_tab_id == Some(tid);
                let is_sel = idx == overflow_selected;
                menu = menu.child(
                    div()
                        .id(("right-overflow-row", tid))
                        .cursor_pointer()
                        .w_full()
                        .h(px(28.0))
                        .px_2()
                        .rounded(px(radius::ROW))
                        .when(is_sel || is_active, |el| {
                            el.bg(ThemeTokens::color(if is_sel {
                                tokens.surface_active_item
                            } else {
                                tokens.surface_subtle
                            }))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .tooltip(text_tooltip(full_tip, tokens))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(lucide_icon(
                                    tab_meta(entry.kind).icon,
                                    13.0,
                                    if is_active {
                                        tokens.text_primary
                                    } else {
                                        tokens.text_secondary
                                    },
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .font_weight(if is_active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(ThemeTokens::color(if is_active {
                                            tokens.text_primary
                                        } else {
                                            tokens.text_secondary
                                        }))
                                        .child(label),
                                ),
                        )
                        .child(
                            div()
                                .id(("right-overflow-close", tid))
                                .cursor_pointer()
                                .w(px(18.0))
                                .h(px(18.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                                .tooltip(text_tooltip("Close tab", tokens))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    app.close_right_tab_id(tid, cx);
                                })),
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.right_pane.close_tab_overflow();
                            app.activate_right_tab_id(tid, cx);
                        })),
                );
            }
            Some(menu)
        } else {
            None
        };

        let split_btn = div()
            .id("right-pane-split-btn")
            .cursor_pointer()
            .w(px(26.0))
            .h(px(26.0))
            .flex_shrink_0()
            .rounded(px(radius::ROW))
            .when(split_menu_open || vis_right.is_some(), |el| {
                el.bg(ThemeTokens::color(if split_menu_open {
                    tokens.surface_active_item
                } else {
                    tokens.surface_subtle
                }))
            })
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(
                Icon::Columns2,
                13.0,
                if split_menu_open || vis_right.is_some() {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                },
            ))
            .tooltip(text_tooltip("Split with…", tokens))
            .on_click(cx.listener(|app, _ev, _w, cx| {
                cx.stop_propagation();
                let _ = app.state.dismiss_transient_activity();
                app.state.right_pane.toggle_split_menu();
                cx.notify();
            }));

        let split_menu = if split_menu_open {
            let active_entry =
                active_tab_id.and_then(|id| tab_entries.iter().copied().find(|e| e.id == id));
            let mut menu = div()
                .id("right-pane-split-menu")
                .absolute()
                .top(px(38.0))
                .right(px(36.0))
                .w(px(240.0))
                .p_1p5()
                .rounded(px(radius::POPOVER))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.surface_raised))
                .shadow(vec![BoxShadow {
                    color: rgba(0x0000_0040).into(),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(24.0),
                    spread_radius: px(0.0),
                }])
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .id("split-mode-toggle")
                        .cursor_pointer()
                        .w_full()
                        .h(px(28.0))
                        .px_2()
                        .rounded(px(radius::ROW))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(if single_pref {
                            "Enable automatic split"
                        } else {
                            "Single view"
                        })
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.right_pane.set_single_view(!single_pref);
                            cx.notify();
                        })),
                );
            if let Some(active) = active_entry {
                for entry in tab_entries.iter().copied().filter(|e| e.id != active.id) {
                    let partner_id = entry.id;
                    let label = tab_titles(app, entry).0;
                    let needed =
                        tool_min_width(active.kind) + tool_min_width(entry.kind) + SPLIT_GUTTER_PX;
                    let fits = can_show_split(active.kind, entry.kind, width, vis_right.is_some());
                    let row = div()
                        .id(("split-partner-row", partner_id))
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded(px(radius::ROW))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .when(fits, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.right_pane.split_with(partner_id);
                                    cx.notify();
                                }))
                        })
                        .child(
                            div()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(if fits {
                                    tokens.text_primary
                                } else {
                                    tokens.text_muted
                                }))
                                .child(format!("Split with {label}")),
                        )
                        .when(!fits, |el| {
                            el.child(
                                div()
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(format!(
                                        "Needs {:.0} px wide (currently {:.0} px)",
                                        needed, width
                                    )),
                            )
                        });
                    menu = menu.child(row);
                }
            }
            Some(menu)
        } else {
            None
        };

        let bar = div()
            .relative()
            .h(px(40.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5()
            .px_2p5()
            .child(tabs_row)
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .when(terminal_active, |row| {
                        row.child(
                            div()
                                .id("term-restart")
                                .cursor_pointer()
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(radius::TRIGGER))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .tooltip(text_tooltip("Restart terminal", tokens))
                                .child(lucide_icon(Icon::RotateCcw, 13.0, tokens.text_secondary))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.restart_terminal(cx);
                                })),
                        )
                        .when(term_running, |actions| {
                            actions.child(
                                div()
                                    .id("term-close")
                                    .cursor_pointer()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(radius::TRIGGER))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .tooltip(text_tooltip("Stop shell", tokens))
                                    .child(lucide_icon(Icon::Square, 12.0, tokens.text_secondary))
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.close_terminal(cx);
                                    })),
                            )
                        })
                    })
                    .child(split_btn)
                    .child(overflow_btn)
                    .child(new_tab_btn),
            )
            // Painted after the pane body, which would otherwise cover the menus.
            .when_some(split_menu, |bar, menu| bar.child(deferred(menu)))
            .when_some(overflow_menu, |bar, menu| bar.child(deferred(menu)));
        Some(bar)
    } else {
        None
    };

    let body = match (vis_left, vis_right) {
        (None, _) => render_right_pane_launcher(app, tokens, cx).into_any_element(),
        (Some(only_id), None) => {
            render_tool_cell(app, only_id, width, tokens, cx).into_any_element()
        }
        (Some(left_id), Some(right_id)) => {
            let left_kind = tab_entries
                .iter()
                .find(|e| e.id == left_id)
                .map_or(RightPaneTab::Files, |e| e.kind);
            let right_kind = tab_entries
                .iter()
                .find(|e| e.id == right_id)
                .map_or(RightPaneTab::Diffs, |e| e.kind);
            let frac = app
                .state
                .right_pane
                .pair_divider_fraction(left_id, right_id);
            let (left_w, right_w) = split_cell_widths(left_kind, right_kind, width, frac);
            let resizing_split = app.resizing_pane == Some(PaneResizeSide::RightSplit);
            let left_el = render_tool_cell(app, left_id, left_w, tokens, cx);
            let right_el = render_tool_cell(app, right_id, right_w, tokens, cx);
            let gutter = div()
                .id("right-split-gutter")
                .w(px(SPLIT_GUTTER_PX))
                .h_full()
                .flex_shrink_0()
                .cursor(CursorStyle::ResizeLeftRight)
                .flex()
                .items_center()
                .justify_center()
                .tooltip(text_tooltip("Drag to resize · Alt+[ / Alt+]", tokens))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _ev, _w, cx| {
                        app.resizing_pane = Some(PaneResizeSide::RightSplit);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(if resizing_split { 2.0 } else { 1.0 }))
                        .h_full()
                        .bg(ThemeTokens::color(if resizing_split {
                            tokens.accent
                        } else {
                            tokens.border_hairline
                        })),
                );
            div()
                .id("right-split-container")
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_row()
                .child(
                    div()
                        .id(("right-cell", left_id))
                        .w(px(left_w))
                        .h_full()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |app, _ev, _w, cx| {
                                if app.state.right_pane.active_tab_id != Some(left_id) {
                                    app.activate_right_tab_id(left_id, cx);
                                }
                            }),
                        )
                        .child(left_el),
                )
                .child(gutter)
                .child(
                    div()
                        .id(("right-cell", right_id))
                        .w(px(right_w))
                        .h_full()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |app, _ev, _w, cx| {
                                if app.state.right_pane.active_tab_id != Some(right_id) {
                                    app.activate_right_tab_id(right_id, cx);
                                }
                            }),
                        )
                        .child(right_el),
                )
                .into_any_element()
        }
    };

    div()
        .id("right-pane")
        .w(px(width))
        .h_full()
        .flex()
        .flex_col()
        .when_some(tab_bar, |pane, bar| pane.child(bar))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(body),
        )
        .into_any_element()
}

fn render_tool_cell(
    app: &mut ZealGuiApp,
    tab_id: u64,
    cell_width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    let Some(entry) = app
        .state
        .right_pane
        .tab_entries
        .iter()
        .copied()
        .find(|e| e.id == tab_id)
    else {
        return div().flex_1().into_any_element();
    };
    let diff_cols = ((cell_width - CODE_ROW_PADDING).max(0.0) / app.code_cell_width) as usize;
    match entry.kind {
        RightPaneTab::SideChat => render_side_chat_tab(app, tab_id, tokens, cx).into_any_element(),
        RightPaneTab::Diffs => {
            render_diffs_tab(app, tab_id, diff_cols, tokens, cx).into_any_element()
        }
        RightPaneTab::Files => {
            render_files_tab(app, tab_id, cell_width, tokens, cx).into_any_element()
        }
        RightPaneTab::Checkpoints => render_checkpoints_tab(app, tokens, cx).into_any_element(),
        RightPaneTab::Terminal => render_terminal_tab(app, tab_id, tokens, cx).into_any_element(),
        RightPaneTab::Browser => render_browser_tab(app, tokens, cx).into_any_element(),
    }
}

/// Renders the compact floating right-pane tool chooser popover.
/// Returns `None` when completely hidden (animation progress `<= 0.005`).
pub(crate) fn render_right_tool_chooser(
    app: &ZealGuiApp,
    layout: crate::right_pane::ToolChooserLayout,
    progress: f32,
    show_open_badges: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    if progress <= 0.005 {
        return None;
    }

    let is_open = app.state.right_pane.tool_chooser.open;
    let selected = app.state.right_pane.tool_chooser.selected_index;
    let compact = app.state.appearance.density.is_compact();
    let row_h = if compact { 28.0 } else { 30.0 };
    let clamped = progress.clamp(0.0, 1.0);
    let offset_y = (1.0 - clamped) * -5.0;

    let mut popover = div()
        .id("right-tool-chooser")
        .absolute()
        .left(px(layout.left))
        .top(px(layout.top + offset_y))
        .w(px(layout.width))
        .opacity(clamped)
        .p(px(6.0))
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow(vec![BoxShadow {
            color: rgba(0x0000_0040).into(),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(0.0),
        }])
        .flex()
        .flex_col()
        .gap(px(2.0));

    if is_open {
        popover = popover
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                }),
            );
    }

    for (idx, opt) in RIGHT_PANE_OPTIONS.iter().enumerate() {
        let tab = opt.tab;
        let is_selected = idx == selected;
        let open_count = app.state.right_pane.count_tabs_of_kind(tab);
        let icon_color = if is_selected {
            tokens.text_primary
        } else {
            tokens.text_secondary
        };

        let mut row = div()
            .id(("right-chooser-item", idx))
            .w_full()
            .h(px(row_h))
            .px_2p5()
            .rounded(px(radius::ROW))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .when(is_selected, |el| {
                el.bg(ThemeTokens::color(tokens.surface_active_item))
            })
            .when(!is_selected && is_open, |el| {
                el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .w(px(16.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(lucide_icon(opt.icon, 14.5, icon_color)),
                    )
                    .child(
                        div()
                            .text_size(px(font_size::BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .truncate()
                            .child(opt.launcher_label),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when(show_open_badges && open_count == 1, |el| {
                        el.child(
                            div()
                                .size(px(5.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.accent)),
                        )
                    })
                    .when(show_open_badges && open_count > 1, |el| {
                        el.child(
                            div()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.accent_soft))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.accent_text))
                                .child(format!("{open_count}")),
                        )
                    })
                    .child(
                        div()
                            .size(px(18.0))
                            .rounded(px(radius::KEYCAP))
                            .bg(ThemeTokens::color(tokens.surface_subtle))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(opt.keycap),
                    ),
            );

        if is_open {
            row = row
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                    }),
                )
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.select_tool_from_chooser(tab, cx);
                }));
        }

        popover = popover.child(row);
    }

    if is_open {
        Some(
            div()
                .id("right-tool-chooser-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        app.dismiss_tool_chooser(true, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        app.dismiss_tool_chooser(true, cx);
                    }),
                )
                .child(popover)
                .into_any_element(),
        )
    } else {
        Some(popover.into_any_element())
    }
}

fn render_right_pane_launcher(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let dur = popup_duration(app.state.appearance.reduced_motion);

    let mut list = div()
        .w_full()
        .max_w(px(260.0))
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .px_2p5()
                .pb_1p5()
                .text_size(px(font_size::SECTION_HEADER))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Open"),
        );

    for (idx, opt) in RIGHT_PANE_OPTIONS.iter().enumerate() {
        let tab = opt.tab;
        let open_count = app.state.right_pane.count_tabs_of_kind(tab);
        list = list.child(
            div()
                .id(("right-launcher-item", idx))
                .cursor_pointer()
                .w_full()
                .h(px(32.0))
                .px_2p5()
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .min_w_0()
                        .child(lucide_icon(opt.icon, 15.0, tokens.text_secondary))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child(opt.launcher_label),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .when(open_count == 1, |row| {
                            row.child(
                                div()
                                    .size(px(5.0))
                                    .rounded_full()
                                    .bg(ThemeTokens::color(tokens.accent)),
                            )
                        })
                        .when(open_count > 1, |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(ThemeTokens::color(tokens.accent_soft))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.accent_text))
                                    .child(format!("{open_count}")),
                            )
                        })
                        .child(
                            div()
                                .size(px(20.0))
                                .rounded(px(radius::KEYCAP))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(opt.keycap),
                        ),
                )
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.open_new_right_tab(tab, cx);
                })),
        );
    }

    div()
        .id("right-pane-launcher")
        .flex_1()
        .min_h_0()
        .w_full()
        .px(px(24.0))
        .py_6()
        .flex()
        .flex_col()
        .items_start()
        .justify_center()
        .child(list)
        .with_animation(
            "right-launcher-enter",
            Animation::new(dur).with_easing(ease_out_cubic),
            |el, delta| el.opacity(delta),
        )
}

fn render_side_chat_tab(
    app: &ZealGuiApp,
    tab_id: u64,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let Some(side) = state.right_pane.side(tab_id) else {
        return div().flex_1().into_any_element();
    };
    let streaming = side.is_streaming();
    let other_busy = !streaming && state.right_pane.is_any_side_chat_busy();
    let focused =
        state.key_target() == KeyTarget::SideChat && state.right_pane.active_tab_id == Some(tab_id);
    let is_empty_chat = side.entries.is_empty();
    let has_side_input = !side.draft.trim().is_empty() || !side.attachments.is_empty();
    let quote_chars = side.quote.as_deref().map_or(0, |q| q.chars().count());
    let quote_oversize = quote_chars > MAX_SIDE_QUOTE_CHARS
        || quote_chars.saturating_add(side.draft.chars().count()) > MAX_SIDE_COMBINED_CHARS;
    let can_send = has_side_input && !other_busy && !streaming && !quote_oversize;
    let quote_preview = side.quote.clone();
    let source_seq = side.source_seq;
    let source_notice = side.source_notice.clone();
    let input_display = if side.draft.is_empty() {
        "Ask a side question…".to_string()
    } else {
        side.draft.clone()
    };

    let active_spec = state.side_model_spec(tab_id);
    let active_reasoning = state.side_reasoning_level(tab_id);
    let inline_reasoning = active_reasoning.filter(|&lvl| lvl != ReasoningLevel::Off);
    let side_menu_open = app.side_model_menu_tab == Some(tab_id);
    let side_trigger = state.side_chat_model_trigger(tab_id);

    let side_composer = div()
        .relative()
        .w_full()
        .max_w(px(520.0))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .id(("side-chat-input", tab_id))
                .cursor_text()
                .w_full()
                .px_3p5()
                .py_3()
                .rounded(px(radius::COMPOSER))
                .border_1()
                .border_color(ThemeTokens::color(if focused {
                    tokens.border_focus
                } else {
                    tokens.border_subtle
                }))
                .bg(ThemeTokens::color(tokens.surface_composer))
                .shadow(vec![BoxShadow {
                    color: rgba(0x0000_0029).into(),
                    offset: point(px(0.0), px(6.0)),
                    blur_radius: px(20.0),
                    spread_radius: px(0.0),
                }])
                .flex()
                .flex_col()
                .gap_2p5()
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.right_pane.activate_tab_id(tab_id);
                    app.state.input_focus = InputFocus::SideChatInput;
                    cx.notify();
                }))
                .when(!side.attachments.is_empty(), |box_el| {
                    let mut chips = div().flex().flex_wrap().items_center().gap_1p5();
                    for (idx, file) in side.attachments.iter().enumerate() {
                        let icon = if file.is_image {
                            Icon::Image
                        } else {
                            Icon::FileText
                        };
                        chips = chips.child(
                            div()
                                .id(("side-attached-file-chip", tab_id * 1000 + idx as u64))
                                .px_2()
                                .py_0p5()
                                .rounded_xl()
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_hairline))
                                .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(lucide_icon(icon, 12.0, tokens.text_secondary))
                                .child(
                                    div()
                                        .max_w(px(140.0))
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .truncate()
                                        .child(sanitize_single_line(&file.name)),
                                )
                                .child(
                                    div()
                                        .id(("remove-side-attached-file", tab_id * 1000 + idx as u64))
                                        .cursor_pointer()
                                        .p_0p5()
                                        .rounded_full()
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(lucide_icon(Icon::X, 10.5, tokens.text_muted))
                                        .tooltip(text_tooltip("Remove attachment", tokens))
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            cx.stop_propagation();
                                            app.state.remove_side_attached_file_for_tab(tab_id, idx);
                                            cx.notify();
                                        })),
                                ),
                        );
                    }
                    box_el.child(chips)
                })
                .when_some(quote_preview, |box_el, quote| {
                    let short = sanitize_single_line(&quote);
                    box_el.child(
                        div()
                            .id(("side-quote-preview", tab_id))
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(radius::ROW))
                            .border_l_2()
                            .border_color(ThemeTokens::color(if quote_oversize {
                                tokens.danger
                            } else {
                                tokens.accent
                            }))
                            .bg(ThemeTokens::color(tokens.surface_subtle))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_size(px(font_size::CAPTION))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child("Quoted context (data only)"),
                                            )
                                            .when_some(source_seq, |row, _seq| {
                                                row.child(
                                                    div()
                                                        .id(("side-back-to-source", tab_id))
                                                        .cursor_pointer()
                                                        .px_1()
                                                        .rounded(px(radius::TRIGGER))
                                                        .text_size(px(font_size::CAPTION))
                                                        .text_color(ThemeTokens::color(
                                                            tokens.accent_text,
                                                        ))
                                                        .hover(|s| {
                                                            s.bg(ThemeTokens::color(tokens.bg_pill))
                                                        })
                                                        .tooltip(text_tooltip(
                                                            "Reveal quoted message in main chat",
                                                            tokens,
                                                        ))
                                                        .child("Back to source")
                                                        .on_click(cx.listener(
                                                            move |app, _ev, _w, cx| {
                                                                cx.stop_propagation();
                                                                let _ = app
                                                                    .state
                                                                    .return_side_tab_to_source(
                                                                        tab_id,
                                                                    );
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(("remove-side-quote", tab_id))
                                            .cursor_pointer()
                                            .p_0p5()
                                            .rounded_full()
                                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                            .tooltip(text_tooltip("Remove quoted excerpt", tokens))
                                            .child(lucide_icon(Icon::X, 10.5, tokens.text_muted))
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                cx.stop_propagation();
                                                if let Some(side) =
                                                    app.state.right_pane.side_mut(tab_id)
                                                {
                                                    side.quote = None;
                                                    side.source_notice = None;
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .max_w_full()
                                    .truncate()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(short),
                            )
                            .when_some(source_notice, |card, notice| {
                                card.child(
                                    div()
                                        .id(("side-source-notice", tab_id))
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(lucide_icon(Icon::Info, 11.5, tokens.text_muted))
                                        .child(notice),
                                )
                            })
                            .when(quote_oversize, |card| {
                                card.child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.danger))
                                        .child(format!(
                                            "Quoted excerpt is too long ({quote_chars} chars). Remove or shorten it to {MAX_SIDE_QUOTE_CHARS} chars or fewer."
                                        )),
                                )
                            }),
                    )
                })
                .when(other_busy, |box_el| {
                    box_el.child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(
                                "Another Side Chat is answering — you can keep editing this draft.",
                            ),
                    )
                })
                .child(
                    div()
                        .min_h(px(32.0))
                        .pl(px(2.0))
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .text_size(px(font_size::COMPOSER))
                        .text_color(ThemeTokens::color(if side.draft.is_empty() {
                            tokens.text_secondary
                        } else {
                            tokens.text_primary
                        }))
                        .when(focused && side.draft.is_empty(), |row| {
                            row.child(caret_bar(app.caret_visible, 15.0, tokens))
                        })
                        .child(input_display)
                        .when(focused && !side.draft.is_empty(), |row| {
                            row.child(caret_bar(app.caret_visible, 15.0, tokens))
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .id(("side-attach-files-btn", tab_id))
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .size(px(26.0))
                                        .rounded_full()
                                        .bg(ThemeTokens::color(tokens.surface_subtle))
                                        .hover(|s| {
                                            s.bg(ThemeTokens::color(tokens.surface_active_item))
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(lucide_icon(Icon::Plus, 13.5, tokens.text_secondary))
                                        .tooltip(text_tooltip("Attach files or images", tokens))
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            cx.stop_propagation();
                                            app.open_side_attach_file_picker_for_tab(tab_id, cx);
                                        })),
                                )
                                .when(streaming, |slot| {
                                    slot.child(
                                        div()
                                            .id(("side-cancel-btn", tab_id))
                                            .cursor_pointer()
                                            .px_2()
                                            .py_0p5()
                                            .rounded(px(radius::TRIGGER))
                                            .bg(ThemeTokens::color(tokens.surface_button_secondary))
                                            .hover(|s| {
                                                s.bg(ThemeTokens::color(
                                                    tokens.surface_button_secondary_hover,
                                                ))
                                            })
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.danger))
                                            .child("Cancel")
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                cx.stop_propagation();
                                                if let Some(sid) =
                                                    app.state.active_session_id.as_deref()
                                                    && let Some(cmd) = app
                                                        .state
                                                        .right_pane
                                                        .side(tab_id)
                                                        .map(|s| s.build_cancel_command(sid))
                                                {
                                                    app.send(cmd);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id(("side-send-btn", tab_id))
                                .when(can_send, |el| el.cursor_pointer())
                                .flex_shrink_0()
                                .size(px(26.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(if can_send {
                                    tokens.accent
                                } else {
                                    tokens.send_disabled_bg
                                }))
                                .flex()
                                .items_center()
                                .justify_center()
                                .tooltip(text_tooltip(
                                    if other_busy {
                                        "Another Side Chat is currently answering"
                                    } else {
                                        "Send side question (Enter)"
                                    },
                                    tokens,
                                ))
                                .child(lucide_icon(
                                    Icon::ArrowUp,
                                    13.0,
                                    if can_send {
                                        tokens.surface_canvas
                                    } else {
                                        tokens.send_disabled_fg
                                    },
                                ))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    app.submit_side_chat_tab(tab_id, cx);
                                })),
                        ),
                ),
        )
        // Borderless Model Selector footer directly below side chat composer
        .child(
            div().flex().items_center().justify_between().px_1().child(
                div()
                    .id(("side-model-selector-btn", tab_id))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::TRIGGER))
                    .when(side_menu_open, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_subtle))
                    })
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(if side_menu_open {
                        tokens.text_primary
                    } else {
                        tokens.text_secondary
                    }))
                    .child(provider_logo(
                        active_spec.provider,
                        13.0,
                        tokens.text_secondary,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(180.0))
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(sanitize_single_line(&side_trigger.name)),
                    )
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
                    .tooltip(text_tooltip(
                        sanitize_single_line(&side_trigger.tooltip),
                        tokens,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        if app.side_model_menu_tab == Some(tab_id) {
                            app.dismiss_model_picker(false);
                        } else {
                            app.open_model_picker(super::ModelPickerOrigin::Side(tab_id));
                        }
                        cx.notify();
                    })),
            ),
        )
        // Reuse the main central composer's compact Model Selector popover
        .when(side_menu_open, |el| {
            el.child(composer::render_model_popover_anchored(
                app,
                is_empty_chat,
                tokens,
                cx,
            ))
        });

    if is_empty_chat {
        return div()
            .flex_1()
            .min_h_0()
            .w_full()
            .px_4()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child("Quick side questions without polluting the main chat context."),
            )
            .child(side_composer)
            .into_any_element();
    }

    let mut entries_col = div()
        .w_full()
        .min_w_0()
        .max_w(px(520.0))
        .py_3()
        .flex()
        .flex_col()
        .gap_2p5();

    for (idx, entry) in side.entries.iter().enumerate() {
        let q_seq = entry.question_seq;
        let mut card = div()
            .id(("side-entry", idx))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_3()
            .rounded(px(radius::CARD))
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .bg(ThemeTokens::color(tokens.surface_raised))
            .child(
                div()
                    .text_size(px(font_size::BASE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(sanitize_untrusted_text(&entry.question)),
            );

        match &entry.answer {
            None => {
                let since = state.side_thinking_since(side, q_seq);
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            ZealMark::relay_when(since.is_some(), since)
                                .foreground(tokens)
                                .reduced_motion(state.appearance.reduced_motion),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Thinking…"),
                        ),
                );
            }
            Some(Ok(ans)) => {
                card =
                    card.child(div().w_full().min_w_0().child(
                        chat::render_sanitized_markdown_content(
                            ans,
                            &app.state.appearance,
                            tokens,
                            (
                                "side-answer-md",
                                tab_id.saturating_mul(10_000).saturating_add(idx as u64),
                            ),
                            chat::LinkUi::new(app, None, cx),
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_end()
                            .pt_1()
                            .child(if entry.promoted {
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.success))
                                    .child("Promoted to main")
                                    .into_any_element()
                            } else {
                                div()
                                    .id(("promote-side", idx))
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(radius::TRIGGER))
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.accent_text))
                                    .child("Promote to Main")
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        if let Some(sid) = app.state.active_session_id.as_deref()
                                            && let Some(cmd) =
                                                app.state.right_pane.side(tab_id).map(|s| {
                                                    s.build_promote_command(sid, Some(q_seq))
                                                })
                                        {
                                            app.send(cmd);
                                            cx.notify();
                                        }
                                    }))
                                    .into_any_element()
                            }),
                    );
            }
            Some(Err(err)) => {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.danger))
                        .child(format!("Error: {}", sanitize_untrusted_text(err))),
                );
            }
        }
        entries_col = entries_col.child(card);
    }

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .id("side-chat-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_4()
                        .flex()
                        .justify_center()
                        .child(entries_col),
                ),
        )
        .child(
            div()
                .w_full()
                .px_4()
                .pb_3()
                .pt_2()
                .flex()
                .justify_center()
                .child(side_composer),
        )
        .into_any_element()
}

pub(crate) fn middle_elide(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    let keep = max_chars - 1;
    let head = keep / 2;
    let tail = keep - head;
    let mut out = String::with_capacity(max_chars + 4);
    for ch in &chars[..head] {
        out.push(*ch);
    }
    out.push('…');
    for ch in &chars[chars.len() - tail..] {
        out.push(*ch);
    }
    out
}

fn change_status_meta(kind: ChangeFileKind, tokens: &ThemeTokens) -> (&'static str, u32) {
    match kind {
        ChangeFileKind::Added => ("A", tokens.success),
        ChangeFileKind::Modified => ("M", tokens.accent_text),
        ChangeFileKind::Deleted => ("D", tokens.danger),
        ChangeFileKind::Renamed => ("R", tokens.warning),
        ChangeFileKind::Conflicted => ("C", tokens.danger),
    }
}

fn attribution_label(attribution: ChangeAttribution) -> &'static str {
    match attribution {
        ChangeAttribution::AlreadyChanged => "Already changed",
        ChangeAttribution::ChangedDuringSession => "Changed during session",
        ChangeAttribution::OriginUnknown => "Origin unknown",
    }
}

fn unavailable_label(reason: ChangeUnavailableReason) -> &'static str {
    match reason {
        ChangeUnavailableReason::Binary => "Binary",
        ChangeUnavailableReason::Oversized => "Oversized",
        ChangeUnavailableReason::UnsupportedText => "Unsupported text",
        ChangeUnavailableReason::Conflicted => "Conflicted",
        ChangeUnavailableReason::MissingOrUnreadable => "Unreadable",
    }
}

fn small_review_pill(label: &'static str, fg: u32, tokens: &ThemeTokens) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.0))
        .rounded(px(radius::TRIGGER))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .text_size(px(font_size::CAPTION))
        .text_color(ThemeTokens::color(fg))
        .child(label)
}

fn short_branch_ref(full: &str) -> &str {
    full.strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/remotes/"))
        .unwrap_or(full)
}

#[allow(clippy::too_many_arguments)]
fn render_changes_list(
    app: &ZealGuiApp,
    tab_id: u64,
    branch_mode: bool,
    list: &ChangesList,
    empty_base_label: &str,
    has_wt: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let mono_family = app.state.appearance.mono_font_family();
    let mono_px = app.state.appearance.mono_px();
    let code_row_height = app.state.appearance.mono_row_height_px();
    let changes_state = list.state.clone();
    let net_totals = list.totals();
    let index_only_count = list.index_only_count();
    let expanded_path = list.expanded_path.clone();
    let expanded_detail = list.expanded_detail.clone();
    let detail_error = list.detail_error.clone();

    match changes_state {
        Some(ChangesViewState::Pending { message }) => div()
            .flex_1()
            .p_3()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child(
                message
                    .as_deref()
                    .map(sanitize_single_line)
                    .unwrap_or_else(|| "Creating isolated worktree…".to_string()),
            )
            .into_any_element(),
        Some(ChangesViewState::Unavailable { reason }) => div()
            .flex_1()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.warning))
                    .child(if branch_mode {
                        "Comparison unavailable"
                    } else {
                        "Checkout changes unavailable"
                    }),
            )
            .child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(sanitize_single_line(&reason)),
            )
            .children(
                app.state
                    .default_base_note(tab_id)
                    .filter(|_| branch_mode)
                    .map(|note| {
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(note)
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        action_pill(
                            "review-retry-btn",
                            "Retry",
                            true,
                            tokens.text_primary,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            if branch_mode {
                                if let Some(cmd) = app.state.request_branch_changes(tab_id, None) {
                                    app.send(cmd);
                                }
                            } else {
                                let cmd = app.state.request_changes(None);
                                app.send(cmd);
                            }
                            cx.notify();
                        })),
                    )
                    .when(!branch_mode, |row| {
                        row.child(
                            action_pill(
                                "review-select-project-btn",
                                "Select Project",
                                true,
                                tokens.text_secondary,
                                tokens,
                            )
                            .on_click(cx.listener(
                                |app, _ev, _w, cx| {
                                    app.open_new_project_modal(cx);
                                },
                            )),
                        )
                    }),
            )
            .into_any_element(),
        Some(ChangesViewState::Summary { files, partial }) => {
            if files.is_empty() && !partial {
                div()
                    .flex_1()
                    .p_3()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(if branch_mode {
                        format!("No differences from {empty_base_label}.")
                    } else {
                        "No uncommitted changes in this checkout.".to_string()
                    })
                    .into_any_element()
            } else {
                let mut list_el = div()
                    .id("review-summary-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1();

                if let Some((file_count, added, removed)) = net_totals {
                    let file_label = if file_count == 1 {
                        "1 file".to_string()
                    } else {
                        format!("{file_count} files")
                    };
                    list_el = list_el.child(
                        div()
                            .id("review-summary-totals")
                            .px_2()
                            .py_1()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .font_family(mono_family)
                                    .text_size(px(font_size::CAPTION))
                                    .child(
                                        div()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(file_label),
                                    )
                                    .child(
                                        div()
                                            .text_color(ThemeTokens::color(tokens.success))
                                            .child(format!("+{added}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(ThemeTokens::color(tokens.danger))
                                            .child(format!("-{removed}")),
                                    ),
                            )
                            .when(!branch_mode && index_only_count > 0, |bar| {
                                bar.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded(px(radius::TRIGGER))
                                        .bg(ThemeTokens::color(tokens.surface_subtle))
                                        .text_size(px(font_size::CAPTION))
                                        .text_color(ThemeTokens::color(tokens.accent_text))
                                        .child(format!("{index_only_count} index only")),
                                )
                            }),
                    );
                }

                if partial {
                    list_el = list_el.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(px(radius::ROW))
                            .bg(ThemeTokens::color(tokens.surface_subtle))
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child("Partial results — showing changes within review budget."),
                    );
                }

                for (idx, file) in files.into_iter().enumerate() {
                    let (status_ch, status_color) = change_status_meta(file.kind, tokens);
                    let is_expanded = expanded_path.as_deref() == Some(file.path.as_str());
                    let display_path = match &file.old_path {
                        Some(old) => format!(
                            "{} → {}",
                            middle_elide(&sanitize_single_line(old), 18),
                            middle_elide(&sanitize_single_line(&file.path), 18)
                        ),
                        None => middle_elide(&sanitize_single_line(&file.path), 36),
                    };
                    let full_tip = match &file.old_path {
                        Some(old) => format!(
                            "{} → {}",
                            sanitize_single_line(old),
                            sanitize_single_line(&file.path)
                        ),
                        None => sanitize_single_line(&file.path),
                    };
                    let path_for_click = file.path.clone();
                    let can_expand =
                        file.unavailable.is_none() && file.kind != ChangeFileKind::Conflicted;

                    let counts_or_status = if let Some(reason) = file.unavailable {
                        small_review_pill(unavailable_label(reason), tokens.warning, tokens)
                            .into_any_element()
                    } else if let (Some(added), Some(removed)) =
                        (file.added_lines, file.removed_lines)
                    {
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .font_family(mono_family)
                            .text_size(px(font_size::CAPTION))
                            .child(
                                div()
                                    .text_color(ThemeTokens::color(tokens.success))
                                    .child(format!("+{added}")),
                            )
                            .child(
                                div()
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .child(format!("-{removed}")),
                            )
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    };

                    let mut row_group = div().flex().flex_col().gap_1().child(
                        div()
                            .id(("review-file-row", idx))
                            .when(can_expand, |el| el.cursor_pointer())
                            .px_2()
                            .py_1p5()
                            .rounded(px(radius::ROW))
                            .when(is_expanded, |el| {
                                el.bg(ThemeTokens::color(tokens.surface_subtle))
                            })
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .tooltip(text_tooltip(full_tip, tokens))
                            .when(can_expand, |el| {
                                el.on_click(cx.listener(move |app, _ev, _w, cx| {
                                    if branch_mode {
                                        if app.state.right_pane.diffs_mut(tab_id).is_some_and(|d| {
                                            d.branch.list.toggle_expand(&path_for_click)
                                        }) && let Some(cmd) = app.state.request_branch_changes(
                                            tab_id,
                                            Some(path_for_click.clone()),
                                        ) {
                                            app.send(cmd);
                                        }
                                    } else if app
                                        .state
                                        .right_pane
                                        .diffs_mut(tab_id)
                                        .is_some_and(|d| d.toggle_change_expand(&path_for_click))
                                    {
                                        let cmd =
                                            app.state.request_changes(Some(path_for_click.clone()));
                                        app.send(cmd);
                                    }
                                    cx.notify();
                                }))
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(mono_family)
                                                    .text_size(px(font_size::CAPTION))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ThemeTokens::color(status_color))
                                                    .child(status_ch),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(font_size::TRIGGER))
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_primary,
                                                    ))
                                                    .child(display_path),
                                            ),
                                    )
                                    .child(counts_or_status),
                            )
                            .when(!branch_mode, |row| {
                                row.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .child(small_review_pill(
                                            attribution_label(file.attribution),
                                            tokens.text_secondary,
                                            tokens,
                                        ))
                                        .when(file.index_only, |meta| {
                                            meta.child(small_review_pill(
                                                "Index only",
                                                tokens.accent_text,
                                                tokens,
                                            ))
                                        })
                                        .when(file.untracked, |meta| {
                                            meta.child(small_review_pill(
                                                "Untracked",
                                                tokens.text_secondary,
                                                tokens,
                                            ))
                                        }),
                                )
                            }),
                    );

                    if is_expanded {
                        if let Some(ref detail) = expanded_detail
                            && detail.path == file.path
                        {
                            let mut hunks_box = div()
                                .id(("review-detail-hunks", idx))
                                .rounded(px(radius::ROW))
                                .bg(ThemeTokens::color(tokens.bg_code))
                                .overflow_x_scroll()
                                .py_1()
                                .flex()
                                .flex_col();
                            for hunk in &detail.file.hunks {
                                hunks_box = hunks_box.child(
                                    div()
                                        .px_2()
                                        .h(px(code_row_height))
                                        .flex()
                                        .items_center()
                                        .font_family(mono_family)
                                        .text_size(px(mono_px))
                                        .bg(ThemeTokens::color(tokens.bg_pill))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(format!(
                                            "@@ -{},{} +{},{} @@",
                                            hunk.old_start,
                                            hunk.old_lines,
                                            hunk.new_start,
                                            hunk.new_lines
                                        )),
                                );
                                for line in &hunk.lines {
                                    let (sign, fg) = match line.kind {
                                        DiffLineKind::Add => ('+', tokens.success),
                                        DiffLineKind::Remove => ('-', tokens.danger),
                                        DiffLineKind::Context => (' ', tokens.text_secondary),
                                    };
                                    hunks_box = hunks_box.child(
                                        div()
                                            .px_2()
                                            .h(px(code_row_height))
                                            .flex()
                                            .items_center()
                                            .font_family(mono_family)
                                            .whitespace_nowrap()
                                            .text_size(px(mono_px))
                                            .text_color(ThemeTokens::color(fg))
                                            .child(format!(
                                                "{sign}{}",
                                                sanitize_single_line(&line.content)
                                            )),
                                    );
                                }
                            }
                            row_group = row_group.child(hunks_box);
                        } else if let Some(ref err) = detail_error {
                            row_group = row_group.child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.warning))
                                    .child(sanitize_single_line(err)),
                            );
                        } else {
                            row_group = row_group.child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Loading diff…"),
                            );
                        }
                    }

                    list_el = list_el.child(row_group);
                }
                list_el.into_any_element()
            }
        }
        None => div()
            .flex_1()
            .p_3()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child(if branch_mode {
                "Loading branch comparison…"
            } else if has_wt {
                "No diff changes in this worktree yet."
            } else {
                "Loading checkout changes…"
            })
            .into_any_element(),
    }
}

fn render_diffs_tab(
    app: &mut ZealGuiApp,
    tab_id: u64,
    cols: usize,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let rows = match app.state.right_pane.diffs_mut(tab_id) {
        Some(diffs) => diffs.rows(cols),
        None => return div().flex_1().into_any_element(),
    };
    let app = &*app;
    let Some(diffs) = app.state.right_pane.diffs(tab_id) else {
        return div().flex_1().into_any_element();
    };
    let branch_mode = diffs.branch.active;
    let has_wt = diffs.worktree_id.is_some();
    let accepted_count = diffs
        .files
        .iter()
        .flat_map(|f| f.hunks.iter())
        .filter(|h| diffs.is_hunk_accepted(&h.id))
        .count();
    let has_review = diffs.review.is_some();
    let busy = app.state.action_in_flight();
    let checkout = diffs.checkout.clone();
    let mono_family = app.state.appearance.mono_font_family();

    let tokens_copy = *tokens;
    let row_count = rows.len();

    // Header describing the confirmed checkout identity (Working tree mode).
    let checkout_header = if !branch_mode {
        checkout.as_ref().map(|co| {
            let mode_label = match co.mode {
                CheckoutMode::Local => "Local",
                CheckoutMode::Worktree => "Worktree",
            };
            let branch_label = if co.unborn {
                "Unborn branch".to_string()
            } else {
                co.branch
                    .as_deref()
                    .map(sanitize_single_line)
                    .unwrap_or_else(|| "HEAD".to_string())
            };
            let base_label = co
                .base_oid
                .as_deref()
                .map(|oid| oid.chars().take(7).collect::<String>());
            let raw_path = co
                .path
                .as_deref()
                .unwrap_or(app.state.workspace_root.as_str());
            let elided_path = middle_elide(&sanitize_single_line(raw_path), 44);
            let full_path_tip = sanitize_single_line(raw_path);

            div()
                .id("review-checkout-header")
                .px_2p5()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .min_w_0()
                                .child(small_review_pill(mode_label, tokens.text_primary, tokens))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(branch_label),
                                )
                                .when_some(base_label, |row, short_oid| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .font_family(mono_family)
                                            .text_size(px(font_size::CAPTION))
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(short_oid),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child("Current checkout"),
                        ),
                )
                .child(
                    div()
                        .id("review-checkout-path")
                        .font_family(mono_family)
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .truncate()
                        .tooltip(text_tooltip(full_path_tip, tokens))
                        .child(elided_path),
                )
        })
    } else {
        None
    };

    // Header describing the branch comparison (Branch mode).
    let comparison = diffs.branch.comparison.as_ref();
    let (_, configured_base) = app
        .state
        .settings
        .review_defaults(&app.state.workspace_root);
    // What "Default" in the base menu stands for.
    let fallback_base = configured_base
        .as_deref()
        .or_else(|| comparison.and_then(|c| c.default_base.as_deref()));
    let effective_base_ref = diffs
        .branch
        .base
        .as_deref()
        .or_else(|| comparison.and_then(|c| c.base.as_deref()))
        .or(fallback_base);
    let empty_base_label = effective_base_ref
        .map(|r| middle_elide(&sanitize_single_line(short_branch_ref(r)), 28))
        .unwrap_or_else(|| "the base branch".to_string());

    // Branch / Base picker. Inline, so it stays in the pane when the ref row wraps.
    let branch_menu_el = if branch_mode && let Some(menu) = diffs.branch.menu {
        let options = diffs.branch.menu_options(menu.side);
        let active_selection = match menu.side {
            BranchMenuSide::Branch => diffs.branch.branch.clone(),
            BranchMenuSide::Base => diffs.branch.base.clone(),
        };
        let default_base_short =
            fallback_base.map(|r| middle_elide(&sanitize_single_line(short_branch_ref(r)), 22));
        let branches_partial = comparison.is_some_and(|c| c.branches_partial);

        let mut popover = div()
            .id("review-branch-menu")
            .w_full()
            .max_h(px(280.0))
            .overflow_y_scroll()
            .track_scroll(&app.branch_menu_scroll)
            .p_1p5()
            .rounded(px(radius::POPOVER))
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .bg(ThemeTokens::color(tokens.surface_raised))
            .flex()
            .flex_col()
            .gap_0p5()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                }),
            );

        for (idx, opt) in options.into_iter().enumerate() {
            let is_checked = opt == active_selection;
            let is_highlighted = idx == menu.selected_index;
            let (label, tip) = match &opt {
                None => match menu.side {
                    BranchMenuSide::Branch => (
                        "Current checkout".to_string(),
                        "Compare the checkout's current HEAD".to_string(),
                    ),
                    BranchMenuSide::Base => match &default_base_short {
                        Some(name) => (
                            format!("Default ({name})"),
                            fallback_base
                                .map(sanitize_single_line)
                                .unwrap_or_else(|| "Repository default base".to_string()),
                        ),
                        None => ("Default".to_string(), "Repository default base".to_string()),
                    },
                },
                Some(full) => {
                    let short = sanitize_single_line(short_branch_ref(full));
                    (middle_elide(&short, 32), sanitize_single_line(full))
                }
            };
            let opt_for_click = opt;
            let side = menu.side;
            popover = popover.child(
                div()
                    .id(("review-branch-opt", idx))
                    .cursor_pointer()
                    .w_full()
                    .h(px(28.0))
                    .px_2()
                    .rounded(px(radius::ROW))
                    .when(is_highlighted, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_row_hover))
                    })
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .tooltip(text_tooltip(tip, tokens))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(label),
                    )
                    .when(is_checked, |row| {
                        row.child(lucide_icon(Icon::Check, 13.0, tokens.accent_text))
                    })
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        if let Some(d) = app.state.right_pane.diffs_mut(tab_id) {
                            match side {
                                BranchMenuSide::Branch => {
                                    d.branch.select_branch(opt_for_click.clone());
                                }
                                BranchMenuSide::Base => {
                                    d.branch.select_base(opt_for_click.clone());
                                }
                            }
                        }
                        if let Some(cmd) = app.state.request_branch_changes(tab_id, None) {
                            app.send(cmd);
                        }
                        cx.notify();
                    })),
            );
        }

        if menu.side == BranchMenuSide::Base && app.state.project_base_candidate(tab_id).is_some() {
            let save_index = diffs.branch.menu_options(menu.side).len();
            popover = popover.child(
                div()
                    .id("review-base-save")
                    .cursor_pointer()
                    .w_full()
                    .h(px(28.0))
                    .flex_shrink_0()
                    .px_2()
                    .rounded(px(radius::ROW))
                    .when(menu.selected_index == save_index, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_row_hover))
                    })
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    .flex()
                    .items_center()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.accent_text))
                    .child("Use as default for this project")
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        if let Some(cmd) = app.state.save_project_base(tab_id) {
                            app.send(cmd);
                        }
                        cx.notify();
                    })),
            );
        }

        if branches_partial {
            popover = popover.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Showing the first 500 branches."),
            );
        }

        Some(popover)
    } else {
        None
    };

    let branch_header = if branch_mode {
        let (branch_display, branch_tip) = if let Some(selected) = diffs.branch.branch.as_deref() {
            let short = sanitize_single_line(short_branch_ref(selected));
            (middle_elide(&short, 24), sanitize_single_line(selected))
        } else if let Some(current) = comparison.and_then(|c| c.branch.as_deref()) {
            let short = sanitize_single_line(short_branch_ref(current));
            (middle_elide(&short, 24), sanitize_single_line(current))
        } else if let Some(revs) = comparison.and_then(|c| c.revisions.as_ref()) {
            let short_oid: String = revs.tip_oid.chars().take(7).collect();
            (
                format!("Detached HEAD ({short_oid})"),
                format!("Detached HEAD ({})", sanitize_single_line(&revs.tip_oid)),
            )
        } else {
            (
                "Current checkout".to_string(),
                "Current checkout".to_string(),
            )
        };

        let (base_display, base_tip) = if let Some(base_ref) = effective_base_ref {
            let short = sanitize_single_line(short_branch_ref(base_ref));
            (middle_elide(&short, 24), sanitize_single_line(base_ref))
        } else {
            ("Choose base".to_string(), "Choose base branch".to_string())
        };

        let caption = if let Some(revs) = comparison.and_then(|c| c.revisions.as_ref()) {
            let short_mb: String = revs.merge_base_oid.chars().take(7).collect();
            format!("Committed changes since {short_mb}. Uncommitted edits are not included.")
        } else {
            "Committed branch changes. Uncommitted edits are not included.".to_string()
        };

        let branch_open = diffs
            .branch
            .menu
            .is_some_and(|m| m.side == BranchMenuSide::Branch);
        let base_open = diffs
            .branch
            .menu
            .is_some_and(|m| m.side == BranchMenuSide::Base);

        let ref_trigger = |id: &'static str,
                           label: String,
                           tip: String,
                           active: bool,
                           side: BranchMenuSide,
                           cx: &mut Context<ZealGuiApp>| {
            div()
                .id(id)
                .cursor_pointer()
                .max_w(px(180.0))
                .px_2()
                .py_1()
                .rounded(px(radius::TRIGGER))
                .border_1()
                .border_color(ThemeTokens::color(if active {
                    tokens.border_focus
                } else {
                    tokens.border_subtle
                }))
                .bg(ThemeTokens::color(if active {
                    tokens.surface_active_item
                } else {
                    tokens.surface_subtle
                }))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                .flex()
                .items_center()
                .gap_1()
                .tooltip(text_tooltip(tip, tokens))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(label),
                )
                .child(lucide_icon(Icon::ChevronDown, 12.0, tokens.text_secondary))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    if let Some(d) = app.state.right_pane.diffs_mut(tab_id) {
                        if d.branch.menu.is_some_and(|m| m.side == side) {
                            d.branch.menu = None;
                        } else {
                            let current_sel = match side {
                                BranchMenuSide::Branch => d.branch.branch.as_ref(),
                                BranchMenuSide::Base => d.branch.base.as_ref(),
                            };
                            let opts = d.branch.menu_options(side);
                            let idx = opts
                                .iter()
                                .position(|o| o.as_ref() == current_sel)
                                .unwrap_or(0);
                            d.branch.menu = Some(BranchMenu {
                                side,
                                selected_index: idx,
                            });
                            app.branch_menu_scroll.scroll_to_item(idx);
                        }
                    }
                    cx.notify();
                }))
        };

        Some(
            div()
                .id("review-branch-header")
                .px_2p5()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(ref_trigger(
                            "branch-picker-trigger",
                            branch_display,
                            branch_tip,
                            branch_open,
                            BranchMenuSide::Branch,
                            cx,
                        ))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child("compared with"),
                        )
                        .child(ref_trigger(
                            "base-picker-trigger",
                            base_display,
                            base_tip,
                            base_open,
                            BranchMenuSide::Base,
                            cx,
                        )),
                )
                .when_some(branch_menu_el, |el, menu| el.child(menu))
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(caption),
                ),
        )
    } else {
        None
    };

    let list_el = if !branch_mode && has_wt && row_count > 0 {
        // Managed worktree mode keeps selectable hunk checkboxes & cross-review findings.
        uniform_list(
            "diff-lines-list",
            row_count,
            cx.processor(
                move |app: &mut ZealGuiApp, range: std::ops::Range<usize>, _w, cx| {
                    let Some(diffs) = app.state.right_pane.diffs(tab_id) else {
                        return Vec::new();
                    };
                    let code_row_height = app.state.appearance.mono_row_height_px();
                    let mono_px = app.state.appearance.mono_px();
                    let mono_family = app.state.appearance.mono_font_family();
                    let code_row = |bg: u32, color: u32, text: String| {
                        div()
                            .w_full()
                            .h(px(code_row_height))
                            .px_2()
                            .flex()
                            .items_center()
                            .font_family(mono_family)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_size(px(mono_px))
                            .bg(ThemeTokens::color(bg))
                            .text_color(ThemeTokens::color(color))
                            .child(text)
                    };
                    range
                        .filter_map(|idx| rows.get(idx).map(|row| (idx, row)))
                        .map(|(idx, row)| match row {
                            DiffRow::FileHeader(text) => code_row(
                                tokens_copy.bg_surface_elevated,
                                tokens_copy.text_primary,
                                text.clone(),
                            )
                            .into_any_element(),
                            DiffRow::HunkHeader { hunk_id, header } => {
                                let hunk_id = hunk_id.clone();
                                let (mark, color) = if diffs.is_hunk_merged(&hunk_id) {
                                    ("merged", tokens_copy.success)
                                } else if diffs.is_hunk_accepted(&hunk_id) {
                                    ("[x]", tokens_copy.accent_text)
                                } else {
                                    ("[ ]", tokens_copy.text_muted)
                                };
                                code_row(tokens_copy.bg_pill, color, format!("{mark} {header}"))
                                    .id(("diff-hunk", idx))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id)
                                        {
                                            diffs.toggle_hunk(&hunk_id);
                                        }
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            }
                            DiffRow::Line { kind, text } => {
                                let color = match kind {
                                    DiffLineKind::Add => tokens_copy.success,
                                    DiffLineKind::Remove => tokens_copy.danger,
                                    DiffLineKind::Context => tokens_copy.text_secondary,
                                };
                                code_row(tokens_copy.bg_code, color, text.clone())
                                    .into_any_element()
                            }
                            DiffRow::Finding { severity, text } => {
                                let color = match severity {
                                    ReviewSeverity::Critical => tokens_copy.danger,
                                    ReviewSeverity::Warning => tokens_copy.warning,
                                    ReviewSeverity::Info => tokens_copy.accent_text,
                                };
                                code_row(tokens_copy.bg_surface_elevated, color, text.clone())
                                    .into_any_element()
                            }
                        })
                        .collect()
                },
            ),
        )
        .flex_1()
        .min_h_0()
        .w_full()
        .into_any_element()
    } else {
        let active_list = if branch_mode {
            &diffs.branch.list
        } else {
            &diffs.changes
        };
        render_changes_list(
            app,
            tab_id,
            branch_mode,
            active_list,
            &empty_base_label,
            has_wt,
            tokens,
            cx,
        )
    };

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        // Quiet borderless Review toolbar
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1p5()
                .child(
                    super::settings::segmented_group(tokens)
                        .child(
                            super::settings::segment_pill(
                                ("diff-mode-working", tab_id as usize),
                                "Working tree",
                                !branch_mode,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let needs_load =
                                        if let Some(d) = app.state.right_pane.diffs_mut(tab_id) {
                                            d.branch.choose_mode(false);
                                            d.changes.state.is_none()
                                        } else {
                                            false
                                        };
                                    if needs_load && app.state.active_session_id.is_some() {
                                        let cmd = app.state.request_changes(None);
                                        app.send(cmd);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            super::settings::segment_pill(
                                ("diff-mode-branch", tab_id as usize),
                                "Branch",
                                branch_mode,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    if let Some(d) = app.state.right_pane.diffs_mut(tab_id) {
                                        d.branch.choose_mode(true);
                                    }
                                    if let Some(cmd) =
                                        app.state.request_branch_changes(tab_id, None)
                                    {
                                        app.send(cmd);
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .id("diff-refresh")
                        .cursor_pointer()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(radius::TRIGGER))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(text_tooltip("Refresh diffs", tokens))
                        .child(lucide_icon(Icon::RotateCcw, 13.5, tokens.text_secondary))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            if branch_mode {
                                if let Some(cmd) = app.state.request_branch_changes(tab_id, None) {
                                    app.send(cmd);
                                }
                            } else {
                                let cmd = app.state.request_changes(None);
                                app.send(cmd);
                                if let Some(wt) = app.state.active_worktree_id.clone() {
                                    if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
                                        diffs.expect_worktree(Some(wt.clone()));
                                    }
                                    app.send(ClientCommand::GetWorktreeDiff { worktree_id: wt });
                                }
                            }
                            cx.notify();
                        })),
                )
                .when(!branch_mode && has_wt, |bar| {
                    bar.child(
                        quiet_toolbar_btn(
                            "diff-review",
                            Icon::Sparkles,
                            "Review",
                            true,
                            tokens.text_secondary,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            if let Some(sid) = app.state.active_session_id.as_deref()
                                && let Some(cmd) = app
                                    .state
                                    .right_pane
                                    .diffs(tab_id)
                                    .and_then(|d| d.build_request_review_command(sid))
                            {
                                app.send(cmd);
                                cx.notify();
                            }
                        })),
                    )
                    .when(has_review, |bar| {
                        bar.child(
                            quiet_toolbar_btn(
                                "diff-fix",
                                Icon::Sparkles,
                                "Fix Findings",
                                true,
                                tokens.accent_text,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    if let Some(sid) = app.state.active_session_id.as_deref()
                                        && let Some(cmd) = app
                                            .state
                                            .right_pane
                                            .diffs(tab_id)
                                            .and_then(|d| d.build_address_findings_command(sid))
                                    {
                                        app.send(cmd);
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    })
                    .child(
                        quiet_toolbar_btn(
                            "diff-merge",
                            Icon::Check,
                            if accepted_count > 0 {
                                "Merge Selected"
                            } else {
                                "Select Hunks"
                            },
                            accepted_count > 0 && !busy,
                            tokens.success,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            let Some(diffs) = app.state.right_pane.diffs(tab_id) else {
                                return;
                            };
                            if let Some(ClientCommand::ApplyWorktreeHunks {
                                worktree_id,
                                selected_hunk_ids,
                            }) = diffs.build_apply_command()
                            {
                                let file_count = diffs
                                    .files
                                    .iter()
                                    .filter(|f| {
                                        f.hunks.iter().any(|h| diffs.is_hunk_accepted(&h.id))
                                    })
                                    .count();
                                app.state.request_confirmation(
                                    PendingConfirmation::MergeWorktreeHunks {
                                        worktree_id,
                                        hunk_ids: selected_hunk_ids,
                                        file_count,
                                    },
                                );
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        quiet_toolbar_btn(
                            "diff-discard",
                            Icon::Trash,
                            "Discard",
                            !busy,
                            tokens.danger,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            if let Some(worktree_id) = app
                                .state
                                .right_pane
                                .diffs(tab_id)
                                .and_then(|d| d.worktree_id.clone())
                            {
                                app.state.request_confirmation(
                                    PendingConfirmation::DiscardWorktree { worktree_id },
                                );
                                cx.notify();
                            }
                        })),
                    )
                }),
        )
        .when_some(checkout_header, |el, header| el.child(header))
        .when_some(branch_header, |el, header| el.child(header))
        .when(!branch_mode, |el| {
            el.when_some(diffs.last_merge_report.clone(), |el, report| {
                el.child(
                    div()
                        .px_2()
                        .py_1()
                        .bg(ThemeTokens::color(tokens.accent_soft))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_single_line(&report)),
                )
            })
        })
        .child(list_el)
        .into_any_element()
}

fn render_files_tab(
    app: &mut ZealGuiApp,
    tab_id: u64,
    pane_width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let Some((explorer_open, compact_show_code, wrap_lines, has_open_file)) =
        app.state.right_pane.files(tab_id).map(|f| {
            (
                f.explorer_open,
                f.compact_show_code,
                f.wrap_lines,
                f.open_path.is_some(),
            )
        })
    else {
        return div().flex_1().into_any_element();
    };
    let split_side_by_side = files_shows_tree_and_code(pane_width, explorer_open);
    let compact_mode = explorer_open && !split_side_by_side;
    let show_explorer = if compact_mode {
        !compact_show_code || !has_open_file
    } else {
        explorer_open
    };
    let show_viewer = if compact_mode {
        compact_show_code && has_open_file
    } else {
        true
    };
    let max_explorer_w =
        (pane_width - FILES_MIN_VIEWER_PX - FILES_DIVIDER_PX).max(FILES_MIN_TREE_PX);
    let default_explorer_w = (pane_width * 0.36).clamp(FILES_MIN_TREE_PX, 240.0);
    let explorer_w = if split_side_by_side {
        app.file_explorer_width_override
            .unwrap_or(default_explorer_w)
            .clamp(FILES_MIN_TREE_PX, max_explorer_w)
    } else if compact_mode && show_explorer {
        pane_width
    } else {
        0.0
    };
    let resizing_explorer = app.resizing_pane == Some(PaneResizeSide::FileExplorer);
    let viewer_w = if split_side_by_side {
        (pane_width - explorer_w - FILES_DIVIDER_PX).max(FILES_MIN_VIEWER_PX)
    } else {
        pane_width.max(120.0)
    };
    let code_cols =
        ((viewer_w - CODE_ROW_PADDING - LINE_NUMBER_WIDTH).max(0.0) / app.code_cell_width) as usize;

    let Some(rows) = app
        .state
        .right_pane
        .files_mut(tab_id)
        .map(|f| f.display_rows(code_cols.max(20)))
    else {
        return div().flex_1().into_any_element();
    };
    let app = &*app;
    let Some(files) = app.state.right_pane.files(tab_id) else {
        return div().flex_1().into_any_element();
    };
    let side_chat_targets: Vec<(u64, String)> = app
        .state
        .right_pane
        .side_chat_tabs()
        .into_iter()
        .map(|(id, inst)| {
            let label = if inst > 1 {
                format!("@Side {inst}")
            } else {
                "@Side".to_string()
            };
            (id, label)
        })
        .collect();
    let tokens_copy = *tokens;

    let root_label = files
        .current_dir
        .as_deref()
        .map(sanitize_single_line)
        .unwrap_or_else(|| {
            app.state
                .left_pane
                .project_display_name(&app.state.workspace_root)
        });
    let has_parent = files.current_dir.is_some();
    let has_expanded = !files.expanded_dirs.is_empty();
    let tree_rows = files.flattened_tree();
    let tree_count = tree_rows.len();
    let active_open_path = files.open_path.clone();
    let more_entries = files.may_miss_entries();

    let explorer_panel = if show_explorer {
        let tree_body = if tree_count == 0 {
            div()
                .flex_1()
                .min_h_0()
                .px_3()
                .py_4()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(if files.pending_dirs.is_empty() {
                    "No files in folder"
                } else {
                    "Loading files…"
                })
                .into_any_element()
        } else {
            let active_path_for_list = active_open_path.clone();
            uniform_list(
                "files-tree-list",
                tree_count,
                cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                    range
                        .map(|idx| {
                            let FileTreeRow {
                                path,
                                name,
                                is_dir,
                                depth,
                                expanded,
                                loading,
                            } = tree_rows[idx].clone();
                            let is_active =
                                !is_dir && active_path_for_list.as_deref() == Some(path.as_str());
                            let indent_px = 8.0 + (depth as f32) * 14.0;
                            let icon = if is_dir {
                                if expanded {
                                    Icon::FolderOpen
                                } else {
                                    Icon::Folder
                                }
                            } else {
                                Icon::File
                            };
                            let icon_color = if is_active {
                                tokens_copy.text_primary
                            } else if is_dir {
                                tokens_copy.text_secondary
                            } else {
                                tokens_copy.text_muted
                            };
                            let display = sanitize_single_line(&name);
                            div()
                                .id(("file-entry", idx))
                                .cursor_pointer()
                                .w_full()
                                .h(px(26.0))
                                .pl(px(indent_px))
                                .pr_2()
                                .rounded(px(radius::ROW))
                                .when(is_active, |row| {
                                    row.bg(ThemeTokens::color(tokens_copy.surface_active_item))
                                })
                                .when(!is_active, |row| {
                                    row.hover(|s| {
                                        s.bg(ThemeTokens::color(tokens_copy.surface_subtle))
                                    })
                                })
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(if is_dir {
                                    lucide_icon(
                                        if expanded {
                                            Icon::ChevronDown
                                        } else {
                                            Icon::ChevronRight
                                        },
                                        11.0,
                                        tokens_copy.text_muted,
                                    )
                                    .into_any_element()
                                } else {
                                    div().w(px(11.0)).flex_shrink_0().into_any_element()
                                })
                                .child(lucide_icon(icon, 13.0, icon_color))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(font_size::TRIGGER))
                                        .font_weight(if is_active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(ThemeTokens::color(if is_active || is_dir {
                                            tokens_copy.text_primary
                                        } else {
                                            tokens_copy.text_secondary
                                        }))
                                        .truncate()
                                        .child(display),
                                )
                                .when(loading, |row| {
                                    row.child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                            .child("…"),
                                    )
                                })
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    if let Some(sid) = app.state.active_session_id.clone() {
                                        if is_dir {
                                            let needs_fetch = app
                                                .state
                                                .right_pane
                                                .files_mut(tab_id)
                                                .is_some_and(|f| f.toggle_dir(&path));
                                            if needs_fetch {
                                                let cmd = app.state.track_file_command(
                                                    Some(tab_id),
                                                    ClientCommand::ListWorkspaceFiles {
                                                        session_id: sid,
                                                        path: Some(path.clone()),
                                                        request_id: None,
                                                    },
                                                );
                                                app.send(cmd);
                                            }
                                        } else if let Some(command) =
                                            app.state.right_pane.files_mut(tab_id).map(|f| {
                                                f.compact_show_code = true;
                                                f.read_page(&sid, path.clone(), 1)
                                            })
                                        {
                                            let command =
                                                app.state.track_file_command(Some(tab_id), command);
                                            app.send(command);
                                        }
                                        cx.notify();
                                    }
                                }))
                                .into_any_element()
                        })
                        .collect()
                }),
            )
            .flex_1()
            .min_h_0()
            .w_full()
            .into_any_element()
        };

        Some(
            div()
                .id("files-explorer-pane")
                .w(px(explorer_w))
                .flex_shrink_0()
                .h_full()
                .bg(ThemeTokens::color(tokens.surface_chrome))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(34.0))
                        .flex_shrink_0()
                        .px_2p5()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(has_parent, |row| {
                                    row.child(
                                        div()
                                            .id("files-up")
                                            .cursor_pointer()
                                            .w(px(20.0))
                                            .h(px(20.0))
                                            .rounded(px(radius::TRIGGER))
                                            .hover(|s| {
                                                s.bg(ThemeTokens::color(tokens.surface_subtle))
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .tooltip(text_tooltip("Parent folder", tokens))
                                            .child(lucide_icon(
                                                Icon::ArrowLeft,
                                                12.0,
                                                tokens.text_secondary,
                                            ))
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                if let Some(sid) =
                                                    app.state.active_session_id.clone()
                                                    && let Some(files) =
                                                        app.state.right_pane.files_mut(tab_id)
                                                {
                                                    let parent = files
                                                        .current_dir
                                                        .as_deref()
                                                        .and_then(|p| p.rsplit_once('/'))
                                                        .map(|(dir, _)| dir.to_string())
                                                        .filter(|s| !s.is_empty());
                                                    files.expect_dir(parent.clone());
                                                    let cmd = app.state.track_file_command(
                                                        Some(tab_id),
                                                        ClientCommand::ListWorkspaceFiles {
                                                            session_id: sid,
                                                            path: parent,
                                                            request_id: None,
                                                        },
                                                    );
                                                    app.send(cmd);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(font_size::SECTION_HEADER))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_muted))
                                        .truncate()
                                        .child(root_label),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                .when(has_expanded, |row| {
                                    row.child(
                                        div()
                                            .id("files-collapse-all")
                                            .cursor_pointer()
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(radius::TRIGGER))
                                            .hover(|s| {
                                                s.bg(ThemeTokens::color(tokens.surface_subtle))
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .tooltip(text_tooltip("Collapse all folders", tokens))
                                            .child(lucide_icon(
                                                Icon::ChevronsUpDown,
                                                12.5,
                                                tokens.text_muted,
                                            ))
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                if let Some(files) =
                                                    app.state.right_pane.files_mut(tab_id)
                                                {
                                                    files.collapse_all_dirs();
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    div()
                                        .id("files-refresh")
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(radius::TRIGGER))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .tooltip(text_tooltip("Refresh files", tokens))
                                        .child(lucide_icon(
                                            Icon::RotateCcw,
                                            12.5,
                                            tokens.text_muted,
                                        ))
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            if let Some(sid) = app.state.active_session_id.clone()
                                                && let Some(dirs) = app
                                                    .state
                                                    .right_pane
                                                    .files_mut(tab_id)
                                                    .map(|f| f.prepare_refresh())
                                            {
                                                for dir in dirs {
                                                    let cmd = app.state.track_file_command(
                                                        Some(tab_id),
                                                        ClientCommand::ListWorkspaceFiles {
                                                            session_id: sid.clone(),
                                                            path: dir,
                                                            request_id: None,
                                                        },
                                                    );
                                                    app.send(cmd);
                                                }
                                                cx.notify();
                                            }
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px_1p5()
                        .pb_2()
                        .flex()
                        .flex_col()
                        .child(tree_body),
                )
                .when(more_entries, |el| {
                    el.child(
                        div()
                            .px_2p5()
                            .py_1()
                            .text_size(px(10.5))
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child(format!(
                                "First {MAX_LISTED_ENTRIES} entries · Ctrl+K for more"
                            )),
                    )
                }),
        )
    } else {
        None
    };

    let mention_preview = files.format_line_range_mention();
    let open_path = files.open_path.clone();
    let selected = files.selected_lines;
    let line_count = rows.len();
    let lines_label = match files.shown_lines() {
        Some((first, last)) => format!(
            "{first}–{last} / {}{}",
            files.total_lines,
            if files.truncated { " · truncated" } else { "" }
        ),
        None => "Empty".to_string(),
    };
    let previous_page = files.previous_page();
    let next_page = files.next_page();

    let (crumb_dir, crumb_file) = match open_path.as_deref() {
        Some(path) => {
            let norm = path.replace('\\', "/");
            match norm.rsplit_once('/') {
                Some((dir, file)) => (Some(sanitize_single_line(dir)), sanitize_single_line(file)),
                None => (None, sanitize_single_line(&norm)),
            }
        }
        None => (None, String::new()),
    };

    let viewer_header = div()
        .h(px(34.0))
        .flex_shrink_0()
        .px_2p5()
        .border_b_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .when(compact_mode && show_viewer, |row| {
                    row.child(
                        div()
                            .id(("files-back-to-tree", tab_id))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(radius::TRIGGER))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(lucide_icon(Icon::ArrowLeft, 12.0, tokens.text_secondary))
                            .child("Back to files")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                if let Some(files) = app.state.right_pane.files_mut(tab_id) {
                                    files.compact_show_code = false;
                                }
                                cx.notify();
                            })),
                    )
                })
                .when(!compact_mode, |row| {
                    row.child(
                        div()
                            .id(("files-toggle-explorer", tab_id))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(radius::TRIGGER))
                            .when(explorer_open, |el| {
                                el.bg(ThemeTokens::color(tokens.surface_subtle))
                            })
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .tooltip(text_tooltip(
                                if explorer_open {
                                    "Hide file explorer"
                                } else {
                                    "Show file explorer"
                                },
                                tokens,
                            ))
                            .child(lucide_icon(
                                Icon::PanelLeft,
                                13.0,
                                if explorer_open {
                                    tokens.text_primary
                                } else {
                                    tokens.text_muted
                                },
                            ))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                if let Some(files) = app.state.right_pane.files_mut(tab_id) {
                                    files.explorer_open = !files.explorer_open;
                                }
                                cx.notify();
                            })),
                    )
                })
                .when(open_path.is_some(), |row| {
                    row.when_some(crumb_dir, |r, dir| {
                        r.child(
                            div()
                                .min_w_0()
                                .max_w(px(140.0))
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(format!("{dir}/")),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(font_size::TRIGGER))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(crumb_file),
                    )
                })
                .when(open_path.is_none(), |row| {
                    row.child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child("Code viewer"),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1()
                .when_some(mention_preview, |row, mention| {
                    let m_main = mention.clone();
                    let mut group = row.child(
                        div()
                            .id(("attach-mention-main", tab_id))
                            .cursor_pointer()
                            .tooltip(text_tooltip("Attach selected lines to main chat", tokens))
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(radius::TRIGGER))
                            .bg(ThemeTokens::color(tokens.accent))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.bg_canvas))
                            .child("@Main")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                if !app.state.composer_text.is_empty()
                                    && !app.state.composer_text.ends_with(' ')
                                {
                                    app.state.composer_text.push(' ');
                                }
                                app.state.composer_text.push_str(&m_main);
                                app.state.composer_text.push(' ');
                                app.state.composer_selection = None;
                                app.state.focus_composer();
                                cx.notify();
                            })),
                    );
                    if side_chat_targets.len() > 1 {
                        for (target_id, label) in &side_chat_targets {
                            let target_id = *target_id;
                            let m_side = mention.clone();
                            group = group.child(
                                div()
                                    .id(("attach-mention-side-target", tab_id * 1000 + target_id))
                                    .cursor_pointer()
                                    .tooltip(text_tooltip(
                                        format!(
                                            "Attach selected lines to {}",
                                            label.trim_start_matches('@')
                                        ),
                                        tokens,
                                    ))
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(radius::TRIGGER))
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.accent_text))
                                    .child(label.clone())
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.state.right_pane.activate_tab_id(target_id);
                                        if let Some(side) = app.state.right_pane.side_mut(target_id)
                                        {
                                            if !side.draft.is_empty() && !side.draft.ends_with(' ')
                                            {
                                                side.draft.push(' ');
                                            }
                                            side.draft.push_str(&m_side);
                                            side.draft.push(' ');
                                        }
                                        app.state.input_focus = InputFocus::SideChatInput;
                                        cx.notify();
                                    })),
                            );
                        }
                    } else {
                        let m_side = mention;
                        group = group.child(
                            div()
                                .id(("attach-mention-side", tab_id))
                                .cursor_pointer()
                                .tooltip(text_tooltip("Attach selected lines to Side Chat", tokens))
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(radius::TRIGGER))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.accent_text))
                                .child("@Side")
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.right_pane.open_tab(RightPaneTab::SideChat);
                                    let draft = &mut app.state.right_pane.active_side_mut().draft;
                                    if !draft.is_empty() && !draft.ends_with(' ') {
                                        draft.push(' ');
                                    }
                                    draft.push_str(&m_side);
                                    draft.push(' ');
                                    app.state.input_focus = InputFocus::SideChatInput;
                                    cx.notify();
                                })),
                        );
                    }
                    group
                })
                .when(open_path.is_some(), |row| {
                    row.child(
                        div()
                            .id(("files-wrap-toggle", tab_id))
                            .cursor_pointer()
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(radius::TRIGGER))
                            .when(wrap_lines, |el| {
                                el.bg(ThemeTokens::color(tokens.surface_subtle))
                            })
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(if wrap_lines {
                                tokens.text_primary
                            } else {
                                tokens.text_secondary
                            }))
                            .tooltip(text_tooltip(
                                if wrap_lines {
                                    "Disable line wrap (horizontal scroll)"
                                } else {
                                    "Enable line wrap"
                                },
                                tokens,
                            ))
                            .child(if wrap_lines { "Wrap" } else { "Scroll" })
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                if let Some(files) = app.state.right_pane.files_mut(tab_id) {
                                    files.toggle_wrap();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .pl_1()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child(lines_label),
                    )
                    .when(
                        previous_page.is_some() || next_page.is_some(),
                        |r| {
                            r.child(page_pill(
                                "file-prev",
                                "Prev",
                                tab_id,
                                previous_page,
                                tokens,
                                cx,
                            ))
                            .child(page_pill(
                                "file-next",
                                "Next",
                                tab_id,
                                next_page,
                                tokens,
                                cx,
                            ))
                        },
                    )
                }),
        );

    let syntax_lang = SyntaxLang::from_path(open_path.as_deref());
    let theme_mode = app.state.theme_mode;

    let viewer_body = if open_path.is_some() {
        uniform_list(
            "file-content-list",
            line_count,
            cx.processor(move |app, range: std::ops::Range<usize>, _window, cx| {
                let code_row_height = app.state.appearance.mono_row_height_px();
                let mono_px = app.state.appearance.mono_px();
                let mono_family = app.state.appearance.mono_font_family();
                range
                    .filter_map(|idx| rows.get(idx).cloned().map(|row| (idx, row)))
                    .map(|(idx, row)| {
                        let FileRow {
                            line: line_no,
                            continued,
                            text,
                        } = row;
                        let is_sel = selected.is_some_and(|(s, e)| line_no >= s && line_no <= e);
                        let highlights = highlight_code_line(&text, syntax_lang, theme_mode);
                        let code_el = if highlights.is_empty() {
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(text)
                                .into_any_element()
                        } else {
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(StyledText::new(text).with_highlights(highlights))
                                .into_any_element()
                        };
                        div()
                            .id(("file-line", idx))
                            .cursor_pointer()
                            .w_full()
                            .h(px(code_row_height))
                            .px_2p5()
                            .flex()
                            .items_center()
                            .font_family(mono_family)
                            .text_size(px(mono_px))
                            .when(is_sel, |el| {
                                el.bg(ThemeTokens::color(tokens_copy.accent_soft))
                            })
                            .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, _w, cx| {
                                if let Some(files) = app.state.right_pane.files_mut(tab_id) {
                                    if ev.modifiers().shift
                                        && let Some((anchor, _)) = files.selected_lines
                                    {
                                        files.select_lines(anchor, line_no);
                                    } else {
                                        files.select_lines(line_no, line_no);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(LINE_NUMBER_WIDTH))
                                    .pr_2()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                    .child(if continued {
                                        String::new()
                                    } else {
                                        format!("{line_no:>5}")
                                    }),
                            )
                            .child(code_el)
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .w_full()
        .py_1()
        .into_any_element()
    } else {
        div()
            .flex_1()
            .min_h_0()
            .px_6()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(lucide_icon(Icon::FileText, 22.0, tokens.text_muted))
            .child(
                div()
                    .text_size(px(font_size::BASE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("No file selected"),
            )
            .child(
                div()
                    .max_w(px(240.0))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .text_center()
                    .child("Pick a file from the explorer on the left. Click or Shift+click lines to @mention."),
            )
            .into_any_element()
    };

    let explorer_splitter = split_side_by_side.then(|| {
        let accent = tokens.accent;
        let hairline = tokens.border_hairline;
        div()
            .id(("files-explorer-splitter", tab_id))
            .group("files-splitter-grp")
            .w(px(FILES_DIVIDER_PX))
            .flex_shrink_0()
            .h_full()
            .cursor(CursorStyle::ResizeLeftRight)
            .flex()
            .items_center()
            .justify_center()
            .tooltip(text_tooltip(
                "Drag to resize · Double-click to reset",
                tokens,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        app.file_explorer_width_override = None;
                        app.resizing_pane = None;
                    } else {
                        app.resizing_pane = Some(PaneResizeSide::FileExplorer);
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(if resizing_explorer { 2.0 } else { 1.0 }))
                    .h_full()
                    .bg(ThemeTokens::color(if resizing_explorer {
                        accent
                    } else {
                        hairline
                    }))
                    .group_hover("files-splitter-grp", move |s| {
                        s.w(px(2.0)).bg(ThemeTokens::color(accent))
                    }),
            )
    });

    div()
        .id(("files-split-view", tab_id))
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_row()
        .when_some(explorer_panel, |row, panel| row.child(panel))
        .when_some(explorer_splitter, |row, splitter| row.child(splitter))
        .when(show_viewer, |row| {
            row.child(
                div()
                    .id(("files-code-viewer-pane", tab_id))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(viewer_header)
                    .child(
                        div()
                            .id(("files-code-scroll-wrap", tab_id))
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .when(!wrap_lines, |el| el.overflow_x_scroll())
                            .flex()
                            .flex_col()
                            .child(viewer_body),
                    ),
            )
        })
        .into_any_element()
}

/// Button that shows another page of the open file.
fn page_pill(
    id: &'static str,
    label: &'static str,
    tab_id: u64,
    start_line: Option<usize>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    action_pill(
        id,
        label,
        start_line.is_some(),
        tokens.text_secondary,
        tokens,
    )
    .on_click(cx.listener(move |app, _ev, _w, cx| {
        if let Some(start_line) = start_line
            && let Some(session_id) = app.state.active_session_id.clone()
            && let Some(path) = app
                .state
                .right_pane
                .files(tab_id)
                .and_then(|f| f.open_path.clone())
            && let Some(command) = app
                .state
                .right_pane
                .files_mut(tab_id)
                .map(|f| f.read_page(&session_id, path, start_line))
        {
            let command = app.state.track_file_command(Some(tab_id), command);
            app.send(command);
            cx.notify();
        }
    }))
}

fn render_checkpoints_tab(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let cp_state = &app.state.right_pane.checkpoints;
    let busy = app.state.action_in_flight();

    let mut list = div()
        .id("checkpoints-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .flex()
        .flex_col()
        .gap_1p5();

    if cp_state.checkpoints.is_empty() {
        list = list.child(
            div()
                .p_2()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No checkpoints recorded for this session yet."),
        );
    } else {
        for (idx, cp) in cp_state.checkpoints.iter().enumerate() {
            let kind_lbl = match cp.kind {
                CheckpointKind::Turn => "turn",
                CheckpointKind::PreShell => "pre-shell",
                CheckpointKind::Safety => "safety",
            };
            let cp_id = cp.checkpoint_id.clone();
            let is_highlighted =
                cp_state.highlighted_checkpoint_id.as_deref() == Some(cp.checkpoint_id.as_str());
            let summary = sanitize_single_line(&cp.summary);
            let summary_for_confirm = summary.clone();
            list = list.child(
                div()
                    .id(("cp-row", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .when(is_highlighted, |el| {
                        el.border_1()
                            .border_color(ThemeTokens::color(tokens.accent))
                    })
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
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .truncate()
                                            .child(summary),
                                    )
                                    .when(is_highlighted, |el| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(ThemeTokens::color(tokens.bg_pill))
                                                .text_xs()
                                                .text_color(ThemeTokens::color(tokens.accent))
                                                .child("Selected"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .child(format!(
                                        "{kind_lbl} · {}",
                                        sanitize_single_line(&cp.checkpoint_id)
                                    )),
                            ),
                    )
                    .child(
                        action_pill("cp-rewind", "Rewind", !busy, tokens.warning, tokens)
                            .id(("cp-rewind", idx))
                            .tooltip(text_tooltip(
                                "Rewind workspace and chat to this checkpoint",
                                tokens,
                            ))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                if let Some(sid) = app.state.active_session_id.clone() {
                                    app.state.request_confirmation(
                                        PendingConfirmation::RewindCheckpoint {
                                            session_id: sid,
                                            checkpoint_id: cp_id.clone(),
                                            summary: summary_for_confirm.clone(),
                                        },
                                    );
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
    }

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px_2()
                .py_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Checkpoints"),
                )
                .child(
                    div()
                        .id("cp-refresh")
                        .cursor_pointer()
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(radius::TRIGGER))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(text_tooltip("Refresh checkpoints", tokens))
                        .child(lucide_icon(Icon::RotateCcw, 14.0, tokens.text_secondary))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.select_right_tab(RightPaneTab::Checkpoints, cx);
                        })),
                ),
        )
        .when_some(cp_state.last_restore_report.clone(), |el, report| {
            el.child(
                div()
                    .px_2()
                    .py_1()
                    .bg(ThemeTokens::color(tokens.accent_soft))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(sanitize_single_line(&report)),
            )
        })
        .child(list)
}

fn render_terminal_tab(
    app: &ZealGuiApp,
    tab_id: u64,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let focused_cell = app.state.right_pane.active_tab_id == Some(tab_id)
        && app.state.input_focus == InputFocus::Terminal;
    let term_key = app
        .state
        .active_session_id
        .as_deref()
        .and_then(|sid| app.state.right_pane.terminal_key_for_tab(sid, tab_id));
    let screen_opt = term_key
        .as_deref()
        .and_then(|k| app.state.right_pane.terminal_for_session(k));
    let scroll_offset = screen_opt.map_or(0, |s| s.scroll_offset());
    let is_exited = screen_opt.is_some_and(|s| s.is_exited());
    let exit_code = screen_opt.and_then(|s| s.exited());

    let mono_family = app.state.appearance.mono_font_family();
    let scroll_key = term_key.clone();
    let mut grid_el = div()
        .id(("terminal-viewport", tab_id))
        .relative()
        .cursor_text()
        .flex_1()
        .min_h_0()
        .w_full()
        .p(px(TERM_PADDING_PX))
        .font_family(mono_family)
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            app.state.right_pane.activate_tab_id(tab_id);
            app.state.input_focus = InputFocus::Terminal;
            cx.notify();
        }))
        .on_scroll_wheel(
            cx.listener(move |app, ev: &gpui::ScrollWheelEvent, _w, cx| {
                let delta_lines = match ev.delta {
                    ScrollDelta::Lines(pt) => pt.y.round() as i32,
                    ScrollDelta::Pixels(pt) => (f32::from(pt.y) / 16.0).round() as i32,
                };
                if let Some(key) = scroll_key.as_deref()
                    && let Some(screen) = app.state.right_pane.terminal_for_session_mut(key)
                {
                    if delta_lines > 0 {
                        screen.scroll_up(delta_lines as usize);
                    } else if delta_lines < 0 {
                        screen.scroll_down(delta_lines.unsigned_abs() as usize);
                    }
                    cx.notify();
                }
            }),
        );

    let entity = cx.entity();
    grid_el = grid_el.child(
        canvas(
            move |bounds, _window, cx| {
                let area = bounds.size;
                if entity.read(cx).terminal_needs_resize(tab_id, area) {
                    let entity = entity.clone();
                    cx.defer(move |cx| {
                        entity.update(cx, |app, cx| app.resize_terminal(tab_id, area, cx));
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    );

    let mono_px = app.state.appearance.mono_px();
    let row_height_px = app.state.appearance.mono_row_height_px();
    if let Some(screen) = screen_opt {
        let grid = screen.cells();
        let cursor = screen.cursor_position();
        let show_cursor =
            focused_cell && !is_exited && !screen.cursor_hidden() && scroll_offset == 0;

        for (r_idx, row_cells) in grid.iter().enumerate() {
            let row_u16 = r_idx as u16;
            let cursor_col = (show_cursor && cursor.0 == row_u16).then_some(usize::from(cursor.1));
            grid_el = grid_el.child(render_terminal_row(
                row_cells,
                cursor_col,
                mono_px,
                row_height_px,
                tokens,
            ));
        }
    } else {
        grid_el = grid_el.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(if term_key.is_some() {
                    "Starting terminal…"
                } else {
                    "The terminal starts with the chat's first message."
                }),
        );
    }

    // Floats over the grid, so the tab bar's controls never move.
    if scroll_offset > 0 {
        grid_el = grid_el.child(
            action_pill("term-bottom", "Bottom", true, tokens.text_primary, tokens)
                .absolute()
                .right(px(TERM_PADDING_PX))
                .bottom(px(TERM_PADDING_PX))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    if let Some(screen) = app.state.active_terminal_mut() {
                        screen.scroll_to_bottom();
                        cx.notify();
                    }
                })),
        );
    }

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .when(is_exited, |el| {
            let msg = match exit_code {
                Some(code) => format!("Shell exited with code {code}"),
                None => "Shell exited".to_string(),
            };
            el.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.surface_raised))
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child(msg),
                    )
                    .child(
                        action_pill(
                            "term-restart-banner",
                            "Restart",
                            true,
                            tokens.text_primary,
                            tokens,
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.restart_terminal(cx);
                        })),
                    ),
            )
        })
        .child(grid_el)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RunStyle {
    fg: u32,
    /// `None` shows the pane behind the text.
    bg: Option<u32>,
    bold: bool,
    italic: bool,
    underline: bool,
}

fn render_terminal_row(
    cells: &[TerminalCell],
    cursor_col: Option<usize>,
    mono_px: f32,
    row_height_px: f32,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .h(px(row_height_px))
        .items_center();
    let mut current_style: Option<RunStyle> = None;
    let mut current_text = String::new();

    let flush = |row: gpui::Div, style: RunStyle, text: String| {
        let mut span = div()
            .text_size(px(mono_px))
            .text_color(ThemeTokens::color(style.fg))
            .whitespace_nowrap()
            .child(text);
        if let Some(bg) = style.bg {
            span = span.bg(ThemeTokens::color(bg));
        }
        if style.bold {
            span = span.font_weight(FontWeight::BOLD);
        }
        if style.italic {
            span = span.italic();
        }
        if style.underline {
            span = span.underline();
        }
        row.child(span)
    };

    for (col_idx, cell) in cells.iter().enumerate() {
        if cell.wide_continuation {
            continue;
        }
        let mut fg = term_color_packed(cell.fg, true, tokens);
        let cell_bg = term_color_packed(cell.bg, false, tokens);
        let mut bg = (cell.bg != TermColor::Default).then_some(cell_bg);
        if cursor_col == Some(col_idx) {
            // Opaque, also when the frosted pane is not.
            fg = tokens.surface_chrome | 0xFF;
            bg = Some(tokens.accent);
        } else if cell.inverse {
            bg = Some(fg);
            fg = cell_bg | 0xFF;
        }
        let style = RunStyle {
            fg,
            bg,
            bold: cell.bold,
            italic: cell.italic,
            underline: cell.underline,
        };
        let glyph = if cell.ch.is_empty() {
            " ".to_string()
        } else {
            sanitize_single_line(&cell.ch)
        };

        if current_style == Some(style) {
            current_text.push_str(&glyph);
        } else {
            if let Some(prev) = current_style.take()
                && !current_text.is_empty()
            {
                row = flush(row, prev, std::mem::take(&mut current_text));
            }
            current_style = Some(style);
            current_text.push_str(&glyph);
        }
    }

    if let Some(prev) = current_style
        && !current_text.is_empty()
    {
        row = flush(row, prev, current_text);
    }

    row
}

fn quiet_toolbar_btn(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    enabled: bool,
    color: u32,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let fg = if enabled { color } else { tokens.text_muted };
    div()
        .id(id)
        .when(enabled, |el| el.cursor_pointer())
        .h(px(26.0))
        .px_2()
        .rounded(px(radius::TRIGGER))
        .when(enabled, |el| {
            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
        })
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(font_size::TRIGGER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(fg))
        .child(lucide_icon(icon, 13.0, fg))
        .child(label)
}

fn action_pill(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    color: u32,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .when(enabled, |el| el.cursor_pointer())
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(tokens.surface_button_secondary))
        .when(enabled, |el| {
            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
        })
        .text_size(px(font_size::TRIGGER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(if enabled {
            color
        } else {
            tokens.text_muted
        }))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::{InlineSpan, MarkdownBlock};
    use crate::right_pane::RightPaneState;

    #[test]
    fn side_chat_and_main_chat_share_sanitized_markdown_parser() {
        let raw = "\u{202e}## Summary\u{0007}\n\n- Check `foo()`\n- See [docs](https://example.com) and [bad](javascript:alert(1))\n\n```rust\nlet p = \"C:\\\\Users\\\\dev\\\\very-long-project\\\\src\\\\main.rs\";\n```";
        let blocks = chat::parse_sanitized_markdown(raw);
        assert_eq!(blocks.len(), 4);
        assert_eq!(
            blocks[0],
            MarkdownBlock::Heading {
                level: 2,
                spans: vec![InlineSpan::Text("Summary".to_string())],
            }
        );
        assert_eq!(
            blocks[1],
            MarkdownBlock::BulletItem(vec![
                InlineSpan::Text("Check ".to_string()),
                InlineSpan::Code("foo()".to_string()),
            ])
        );
        assert_eq!(
            blocks[2],
            MarkdownBlock::BulletItem(vec![
                InlineSpan::Text("See ".to_string()),
                InlineSpan::Link {
                    label: "docs".to_string(),
                    url: "https://example.com/".to_string(),
                },
                InlineSpan::Text(" and ".to_string()),
                InlineSpan::Text("bad".to_string()),
            ])
        );
        assert_eq!(
            blocks[3],
            MarkdownBlock::CodeBlock {
                lang: Some("rust".to_string()),
                code: "let p = \"C:\\\\Users\\\\dev\\\\very-long-project\\\\src\\\\main.rs\";"
                    .to_string(),
                closed: true,
            }
        );

        // Partial/streaming answer parses cleanly without panic.
        let streaming = "Working **now and `open\n\n```ts\nconst x = 1;";
        let streaming_blocks = chat::parse_sanitized_markdown(streaming);
        assert!(matches!(
            streaming_blocks.last(),
            Some(MarkdownBlock::CodeBlock {
                lang: Some(lang),
                closed: false,
                ..
            }) if lang == "ts"
        ));
    }

    #[test]
    fn promote_command_payload_unchanged_with_markdown_answers() {
        use crate::right_pane::SideChatEntry;

        let mut pane = RightPaneState::default();
        let tab_a = pane.open_new_tab(RightPaneTab::SideChat);
        let tab_b = pane.open_new_tab(RightPaneTab::SideChat);

        if let Some(side_a) = pane.side_mut(tab_a) {
            side_a.entries.push(SideChatEntry {
                question_seq: 10,
                question: "Explain error".to_string(),
                answer: Some(Ok(
                    "## Fix\n\n- Update `main.rs`\n- See [ref](https://example.com)".to_string(),
                )),
                promoted: false,
            });
        }
        if let Some(side_b) = pane.side_mut(tab_b) {
            side_b.entries.push(SideChatEntry {
                question_seq: 20,
                question: "Second tab".to_string(),
                answer: Some(Ok("```rust\nfn ok() {}\n```".to_string())),
                promoted: false,
            });
        }

        let seq_a = pane.side(tab_a).map(|s| s.entries[0].question_seq);
        let cmd = pane
            .side(tab_a)
            .map(|s| s.build_promote_command("sess-1", seq_a));
        assert_eq!(
            cmd,
            Some(ClientCommand::PromoteSideChatToMain {
                session_id: "sess-1".to_string(),
                question_seq: seq_a,
            })
        );
    }
}
