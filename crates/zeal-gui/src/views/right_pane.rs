//! Tabbed Right Pane: Side Chat, Diffs & Worktrees, Files viewer, Checkpoints
//! timeline, and Embedded PTY Terminal.

use crate::actions::{
    InputFocus, KeyTarget, PendingConfirmation, reveal_hidden_characters, sanitize_single_line,
    sanitize_untrusted_text, term_color_packed,
};
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon, provider_logo};
use crate::models::ReasoningLevel;
use crate::right_pane::{
    BranchMenu, BranchMenuSide, ChangesList, ChangesViewState, DiffBlockEdge, FILES_DIVIDER_PX,
    FILES_MIN_TREE_PX, FILES_MIN_VIEWER_PX, FileRow, FileTreeRow, MAX_LISTED_ENTRIES,
    MAX_SIDE_COMBINED_CHARS, MAX_SIDE_QUOTE_CHARS, ReviewListMode, ReviewNoteTone, ReviewRow,
    ReviewRows, RightPaneTab, RightPaneTabEntry, SPLIT_GUTTER_PX, SplitMenuAction,
    anchored_review_scroll_index, files_shows_tree_and_code, has_inline_diff,
    should_highlight_diff_line, split_cell_widths, tab_strip_viewport_width,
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
    Animation, AnimationExt, BoxShadow, ClipboardItem, Context, CursorStyle, FontWeight,
    IntoElement, KeyDownEvent, ListHorizontalSizingBehavior, MouseButton, MouseDownEvent,
    ParentElement, ScrollDelta, Styled, StyledText, canvas, deferred, div, point, prelude::*, px,
    rgba, uniform_list,
};
use zeal_protocol::PullChecksState;
use zeal_protocol::{
    ChangeAttribution, ChangeFileKind, ChangeUnavailableReason, CheckoutMode, CheckpointKind,
    ClientCommand, DiffLineKind, FileDiffStatus, ReviewSeverity,
};

/// Space at the left and right of code, and the border of the pane.
const CODE_ROW_PADDING: f32 = 17.0;
/// Horizontal padding/margins reserved around diff code lines when wrapping.
const DIFF_ROW_PADDING: f32 = 24.0;
/// Horizontal padding plus breathing room added to `widest_diff_cols * cell` when unwrapped.
const DIFF_LINE_HORIZONTAL_PADDING: f32 = 16.0;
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
    if tab == RightPaneTab::Pull {
        return &RightPaneOptionMeta {
            tab: RightPaneTab::Pull,
            icon: Icon::GitBranch,
            launcher_label: "Pull request",
            keycap: "",
        };
    }
    RIGHT_PANE_OPTIONS
        .iter()
        .find(|meta| meta.tab == tab)
        .unwrap_or(&RIGHT_PANE_OPTIONS[0])
}

fn tab_titles(app: &ZealGuiApp, entry: RightPaneTabEntry) -> (String, String) {
    // Shells put the user name and folder into the title.
    let session_id = app
        .state
        .active_session_id
        .as_deref()
        .filter(|_| !app.state.privacy_mode());
    app.state.right_pane.tab_titles(session_id, entry)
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
    let split_menu_selected = app.state.right_pane.split_menu_selected;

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
                    .tab_index(0)
                    .cursor_pointer()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .overflow_hidden()
                    .min_w(px(strip_viewport.clamp(76.0, 100.0)))
                    .max_w(px(152.0))
                    .h(px(28.0))
                    .px_2()
                    .rounded(px(radius::ROW))
                    .border_1()
                    .border_color(ThemeTokens::color(0x0000_0000))
                    .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                    .tooltip(text_tooltip(full_tip, tokens))
                    .when(is_active, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_active_item))
                    })
                    .when(is_partner, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_subtle))
                    })
                    .when(!is_active && !is_partner, |el| {
                        el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    })
                    .text_color(ThemeTokens::color(if is_active || is_partner {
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
                                    .w(px(14.0))
                                    .h(px(14.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(lucide_icon(meta.icon, 13.0, icon_color)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(px(font_size::TRIGGER))
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .id(("right-tab-close", tab_id))
                            .tab_index(0)
                            .cursor_pointer()
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .border_1()
                            .border_color(ThemeTokens::color(0x0000_0000))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if is_active { 1.0 } else { 0.0 })
                            .group_hover(tab_grp, |s| s.opacity(1.0))
                            .focus(|s| {
                                s.opacity(1.0)
                                    .border_color(ThemeTokens::color(tokens.border_focus))
                            })
                            .hover(|s| {
                                s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover))
                            })
                            .tooltip(text_tooltip("Close tab", tokens))
                            .child(lucide_icon(
                                Icon::X,
                                11.0,
                                if is_active {
                                    tokens.text_secondary
                                } else {
                                    tokens.text_muted
                                },
                            ))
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                cx.stop_propagation();
                let _ = app.state.dismiss_transient_activity();
                app.state.right_pane.toggle_split_menu_for_width(width);
                cx.notify();
            }));

        let split_menu = if split_menu_open {
            let items = app.state.right_pane.split_menu_items(width);
            let mut menu = div()
                .id("right-pane-split-menu")
                .absolute()
                .top(px(38.0))
                .right(px(36.0))
                .w(px(248.0))
                .p_1p5()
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
                .gap_0p5()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                    }),
                );

            for (idx, item) in items.into_iter().enumerate() {
                let action = item.action;
                let is_selected = idx == split_menu_selected && item.enabled;
                let label = match action {
                    SplitMenuAction::SingleView => "Single view".to_string(),
                    SplitMenuAction::SplitWith(partner_id) => {
                        let partner_label = tab_entries
                            .iter()
                            .copied()
                            .find(|e| e.id == partner_id)
                            .map(|e| tab_titles(app, e).0)
                            .unwrap_or_else(|| "Tool".to_string());
                        format!("Split with {partner_label}")
                    }
                };
                let row_id = match action {
                    SplitMenuAction::SingleView => ("split-mode-toggle", 0u64),
                    SplitMenuAction::SplitWith(partner_id) => ("split-partner-row", partner_id),
                };
                let row = div()
                    .id(row_id)
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .rounded(px(radius::ROW))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(is_selected, |el| {
                        el.bg(ThemeTokens::color(if item.active {
                            tokens.surface_active_item
                        } else {
                            tokens.surface_row_hover
                        }))
                    })
                    .when(!is_selected && item.active, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_subtle))
                    })
                    .when(item.enabled, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.state
                                    .right_pane
                                    .activate_split_menu_action(action, width);
                                cx.notify();
                            }))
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
                                    .truncate()
                                    .text_size(px(font_size::TRIGGER))
                                    .font_weight(if item.active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(ThemeTokens::color(if item.enabled {
                                        tokens.text_primary
                                    } else {
                                        tokens.text_muted
                                    }))
                                    .child(label),
                            )
                            .when_some(item.required_width, |col, needed| {
                                col.child(
                                    div()
                                        .text_size(px(font_size::CAPTION))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(format!(
                                            "Needs {:.0} px wide (currently {:.0} px)",
                                            needed, width
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(16.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(item.active, |slot| {
                                slot.child(lucide_icon(Icon::Check, 13.0, tokens.accent_text))
                            }),
                    );
                menu = menu.child(row);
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

fn render_pull_tab(
    app: &ZealGuiApp,
    id: u64,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement + use<> {
    use zeal_protocol::{PullTabPage, PullTabSection::*};
    let Some(tab) = app.state.right_pane.pull_tabs.get(&id) else {
        return div();
    };
    let url = tab.key.canonical_url();
    let section = tab.section;
    let color = ThemeTokens::color;
    let muted = color(tokens.text_secondary);
    let mono = app.state.appearance.mono_font_family();
    let counts = |added: u64, removed: u64| {
        div()
            .flex()
            .flex_none()
            .gap_1p5()
            .font_family(mono)
            .text_xs()
            .child(
                div()
                    .text_color(color(tokens.success))
                    .child(format!("+{added}")),
            )
            .child(
                div()
                    .text_color(color(tokens.danger))
                    .child(format!("-{removed}")),
            )
    };
    let mut source = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .text_xs()
        .child(
            div()
                .id(("pr-source", id))
                .flex()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .text_color(muted)
                .hover(|s| s.text_color(color(tokens.accent)))
                .child(lucide_icon(Icon::GitBranch, 13.0, tokens.accent))
                .child(div().truncate().child(format!(
                    "{}/{} #{} \u{2197}",
                    tab.key.owner, tab.key.repo, tab.key.number
                )))
                .on_click(cx.listener(move |app, _, _, cx| app.open_web_link(&url, cx))),
        );
    let mut pane = div()
        .size_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .text_sm();
    if let Some(meta) = &tab.summary {
        let tint = match meta.state.as_str() {
            "Merged" => tokens.accent,
            "Open" => tokens.success,
            "Closed" => tokens.danger,
            _ => tokens.text_secondary,
        };
        source = source.child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .text_color(color(tint))
                .child(div().size(px(6.)).rounded_full().bg(color(tint)))
                .child(meta.state.clone()),
        );
        let branch = |name: String| {
            div()
                .min_w_0()
                .truncate()
                .font_family(mono)
                .text_xs()
                .text_color(muted)
                .child(name)
        };
        pane = pane
            .child(source)
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(meta.title.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(format!("@{}", meta.author)),
                    )
                    .child(div().text_color(muted).child(format!(
                        "Updated {}",
                        meta.updated.split('T').next().unwrap_or_default()
                    ))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(branch(meta.base.clone()))
                    .child(lucide_icon(Icon::ArrowLeft, 12., tokens.text_muted))
                    .child(branch(meta.head.clone()))
                    .child(div().flex_1())
                    .child(counts(meta.additions, meta.deletions)),
            );
    } else {
        pane = pane.child(source);
    }
    let mut strip = div()
        .flex()
        .flex_none()
        .p_0p5()
        .rounded_md()
        .bg(color(tokens.surface_subtle))
        .text_xs();
    for (label, target) in [("Summary", Summary), ("Timeline", Timeline), ("Code", Code)] {
        let text = if target == Code
            && let Some(meta) = &tab.summary
        {
            format!("Code  {}", meta.files)
        } else {
            label.into()
        };
        strip = strip.child(
            div()
                .id((label, id))
                .flex_1()
                .flex()
                .justify_center()
                .cursor_pointer()
                .py_1()
                .rounded_md()
                .text_color(muted)
                .hover(|s| s.text_color(color(tokens.text_primary)))
                .when(section == target, |el| {
                    el.bg(color(tokens.surface_active_item))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(tokens.text_primary))
                })
                .child(text)
                .on_click(cx.listener(move |app, _, _, cx| app.load_pull_tab(id, target, cx))),
        );
    }
    let mut body = div()
        .id((
            match section {
                Summary => "pr-summary",
                Code => "pr-code",
                Timeline => "pr-timeline",
            },
            id,
        ))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pt_1();
    let more = div()
        .text_xs()
        .text_color(muted)
        .py_2()
        .child("First 30 entries shown. Open GitHub for the full list.");
    match &tab.page {
        None => {
            body = body.child(
                super::Loading::inline(
                    "Loading\u{2026}",
                    tokens,
                    app.state.appearance.reduced_motion,
                )
                .key(format!("pull-{id}")),
            )
        }
        Some(Err(msg)) => {
            body = body.child(div().child(msg.clone())).child(
                div()
                    .id(("retry-pr", id))
                    .cursor_pointer()
                    .text_color(color(tokens.accent))
                    .child("Retry")
                    .on_click(cx.listener(move |app, _, _, cx| app.load_pull_tab(id, section, cx))),
            )
        }
        Some(Ok(PullTabPage::Summary(meta))) => {
            let mut links = chat::LinkUi::new(app, None, cx);
            links.origin = Some((tab.key.owner.clone(), tab.key.repo.clone()));
            body = body
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pb_2()
                        .text_xs()
                        .text_color(muted)
                        .child(lucide_icon(Icon::FileText, 13., tokens.text_secondary))
                        .child("Description"),
                )
                .child(chat::render_sanitized_markdown_content(
                    &meta.body,
                    &app.state.appearance,
                    tokens,
                    ("pull-description", id),
                    links,
                ));
        }
        Some(Ok(PullTabPage::Timeline(events))) => {
            if events.is_empty() {
                body = body.child("No activity yet.");
            }
            for event in events {
                let icon = match event.action.as_str() {
                    "committed" | "merged" => Icon::GitBranch,
                    "closed" | "reviewed" => Icon::Check,
                    _ => Icon::Clock,
                };
                let date = event
                    .date
                    .replace('T', " ")
                    .chars()
                    .take(16)
                    .collect::<String>();
                body = body.child(
                    div()
                        .flex()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_1()
                                .pt_0p5()
                                .child(lucide_icon(icon, 14., tokens.accent))
                                .child(
                                    div()
                                        .w(px(1.))
                                        .flex_1()
                                        .mb_1()
                                        .bg(color(tokens.border_subtle)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .pb_4()
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .text_xs()
                                        .child(
                                            div()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(event.author.clone()),
                                        )
                                        .child(div().text_color(muted).child(event.action.clone())),
                                )
                                .when(!event.text.is_empty(), |el| el.child(event.text.clone()))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .text_xs()
                                        .text_color(muted)
                                        .when(!event.sha.is_empty(), |el| {
                                            el.child(
                                                div().font_family(mono).child(event.sha.clone()),
                                            )
                                        })
                                        .child(date),
                                ),
                        ),
                );
            }
            if events.len() == 30 {
                body = body.child(more);
            }
        }
        Some(Ok(PullTabPage::Code(files))) => {
            if files.is_empty() {
                body = body.child("No changed files.");
            }
            for (idx, file) in files.iter().enumerate() {
                let open = tab.expanded_file == Some(idx);
                let (dir, name) = file
                    .path
                    .rsplit_once('/')
                    .unwrap_or(("", file.path.as_str()));
                body = body.child(
                    div()
                        .id(("pr-file", idx))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .gap_2()
                        .px_1()
                        .py_2()
                        .rounded_md()
                        .hover(|s| s.bg(color(tokens.surface_row_hover)))
                        .tooltip(text_tooltip(file.path.clone(), tokens))
                        .child(lucide_icon(
                            if open {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            12.,
                            tokens.text_secondary,
                        ))
                        .child(lucide_icon(Icon::FileDiff, 14., tokens.accent))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(div().truncate().child(name.to_string()))
                                .when(!dir.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(dir.to_string()),
                                    )
                                }),
                        )
                        .child(counts(file.additions, file.deletions))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(tab) = app.state.right_pane.pull_tabs.get_mut(&id) {
                                tab.expanded_file = (!open).then_some(idx);
                            }
                            cx.notify();
                        })),
                );
                if open {
                    let mut patch = div()
                        .id(("pull-patch", idx))
                        .overflow_x_scroll()
                        .font_family(mono)
                        .text_xs()
                        .pl_2()
                        .pb_2();
                    for line in file.patch.lines().take(160) {
                        let tint = match line.as_bytes().first() {
                            Some(b'+') => tokens.success,
                            Some(b'-') => tokens.danger,
                            Some(b'@') => tokens.accent,
                            _ => tokens.text_secondary,
                        };
                        patch = patch.child(
                            div()
                                .whitespace_nowrap()
                                .text_color(color(tint))
                                .child(line.to_string()),
                        );
                    }
                    if file.patch.is_empty() || file.truncated || file.patch.lines().count() > 160 {
                        patch = patch.child(
                            div()
                                .text_color(muted)
                                .child("Full diff available on GitHub."),
                        );
                    }
                    body = body.child(patch);
                }
            }
            if files.len() == 30 {
                body = body.child(more);
            }
        }
    }
    pane.child(strip).child(body)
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
    match entry.kind {
        RightPaneTab::SideChat => render_side_chat_tab(app, tab_id, tokens, cx).into_any_element(),
        RightPaneTab::Diffs => {
            render_diffs_tab(app, tab_id, cell_width, tokens, cx).into_any_element()
        }
        RightPaneTab::Files => {
            render_files_tab(app, tab_id, cell_width, tokens, cx).into_any_element()
        }
        RightPaneTab::Pull => render_pull_tab(app, tab_id, tokens, cx).into_any_element(),
        RightPaneTab::Checkpoints => render_checkpoints_tab(app, tokens, cx).into_any_element(),
        RightPaneTab::Terminal => render_terminal_tab(app, tab_id, tokens, cx).into_any_element(),
        RightPaneTab::Browser => render_browser_tab(app, cell_width, tokens, cx).into_any_element(),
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
    let compact = state.appearance.density.is_compact();
    let dock_progress = app.side_composer_dock_progress(tab_id).clamp(0.0, 1.0);
    let stacked = side.draft.contains('\n')
        || !side.attachments.is_empty()
        || side.quote.is_some()
        || other_busy;
    let left_controls_w = 34.0;
    let right_controls_w = if streaming { 96.0 } else { 34.0 };
    let geom = crate::anim::ComposerDockGeometry::compute(
        dock_progress,
        compact,
        stacked,
        left_controls_w,
        right_controls_w,
    );
    let side_trigger_bounds_slot = app.side_model_trigger_bounds.clone();

    let side_composer = div()
        .relative()
        .w_full()
        .min_w_0()
        .max_w(px(520.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .id(("side-chat-input", tab_id))
                .cursor_text()
                .w_full()
                .min_w_0()
                .px(px(geom.pad_x))
                .py(px(geom.pad_y))
                .rounded(px(geom.corner_radius))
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
                .gap_2()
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
                            .min_w_0()
                            .overflow_hidden()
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
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(font_size::CAPTION))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .truncate()
                                            .child("Quoted (data only)"),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .when_some(source_seq, |row, _seq| {
                                                row.child(
                                                    div()
                                                        .id(("side-back-to-source", tab_id))
                                                        .tab_index(0)
                                                        .cursor_pointer()
                                                        .flex_shrink_0()
                                                        .whitespace_nowrap()
                                                        .px_1()
                                                        .rounded(px(radius::TRIGGER))
                                                        .border_1()
                                                        .border_color(ThemeTokens::color(0x0000_0000))
                                                        .focus(|s| {
                                                            s.border_color(ThemeTokens::color(
                                                                tokens.border_focus,
                                                            ))
                                                            .bg(ThemeTokens::color(tokens.bg_pill))
                                                        })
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
                                                        .on_key_down(cx.listener(
                                                            move |app, ev: &KeyDownEvent, _w, cx| {
                                                                if ev.keystroke.key == "enter"
                                                                    || ev.keystroke.key == "space"
                                                                {
                                                                    cx.stop_propagation();
                                                                    let _ = app
                                                                        .state
                                                                        .return_side_tab_to_source(
                                                                            tab_id,
                                                                        );
                                                                    cx.notify();
                                                                }
                                                            },
                                                        ))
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
                                            })
                                            .child(
                                                div()
                                                    .id(("remove-side-quote", tab_id))
                                                    .tab_index(0)
                                                    .cursor_pointer()
                                                    .flex_shrink_0()
                                                    .p_0p5()
                                                    .rounded_full()
                                                    .border_1()
                                                    .border_color(ThemeTokens::color(0x0000_0000))
                                                    .focus(|s| {
                                                        s.border_color(ThemeTokens::color(
                                                            tokens.border_focus,
                                                        ))
                                                        .bg(ThemeTokens::color(tokens.bg_pill))
                                                    })
                                                    .hover(|s| {
                                                        s.bg(ThemeTokens::color(tokens.bg_pill))
                                                    })
                                                    .tooltip(text_tooltip(
                                                        "Remove quoted excerpt",
                                                        tokens,
                                                    ))
                                                    .child(lucide_icon(
                                                        Icon::X,
                                                        10.5,
                                                        tokens.text_muted,
                                                    ))
                                                    .on_key_down(cx.listener(
                                                        move |app, ev: &KeyDownEvent, _w, cx| {
                                                            if ev.keystroke.key == "enter"
                                                                || ev.keystroke.key == "space"
                                                            {
                                                                cx.stop_propagation();
                                                                if let Some(side) = app
                                                                    .state
                                                                    .right_pane
                                                                    .side_mut(tab_id)
                                                                {
                                                                    side.quote = None;
                                                                    side.source_notice = None;
                                                                }
                                                                cx.notify();
                                                            }
                                                        },
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |app, _ev, _w, cx| {
                                                            cx.stop_propagation();
                                                            if let Some(side) = app
                                                                .state
                                                                .right_pane
                                                                .side_mut(tab_id)
                                                            {
                                                                side.quote = None;
                                                                side.source_notice = None;
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(34.0))
                                    .overflow_hidden()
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
                        .relative()
                        .w_full()
                        .min_w_0()
                        .min_h(px(geom.body_min_h))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .pl(px(geom.input_pad_left))
                                .pr(px(geom.input_pad_right))
                                .pb(px(geom.input_pad_bottom))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .min_h(px(28.0))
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
                                ),
                        )
                        .child(
                            div()
                                .id(("side-attach-files-btn", tab_id))
                                .absolute()
                                .left_0()
                                .bottom(px(1.0))
                                .cursor_pointer()
                                .flex_shrink_0()
                                .size(px(26.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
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
                        .child(
                            div()
                                .absolute()
                                .right_0()
                                .bottom(px(1.0))
                                .h(px(26.0))
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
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
                                })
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
                                                match app
                                                    .state
                                                    .settings
                                                    .parsed_config
                                                    .desktop
                                                    .send_shortcut
                                                {
                                                    zeal_core::SendShortcut::Enter => {
                                                        "Send side question (Enter)"
                                                    }
                                                    zeal_core::SendShortcut::CtrlEnter => {
                                                        if cfg!(target_os = "macos") {
                                                            "Send side question (Cmd+Enter)"
                                                        } else {
                                                            "Send side question (Ctrl+Enter)"
                                                        }
                                                    }
                                                }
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
                ),
        )
        // Borderless Model Selector footer directly below side chat composer
        .child(
            div().flex().items_center().justify_between().px_1().child(
                div()
                    .id(("side-model-selector-btn", tab_id))
                    .relative()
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
                    .child(
                        div().absolute().inset_0().child(
                            gpui::canvas(
                                move |bounds, _window, _cx| {
                                    *side_trigger_bounds_slot.borrow_mut() = Some(bounds);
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
                app, false, false, tokens, cx,
            ))
        });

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

    let mut top_region = div()
        .w_full()
        .min_w_0()
        .min_h_0()
        .flex_basis(px(0.0))
        .flex()
        .flex_col();
    top_region.style().flex_grow = Some(geom.top_flex_grow);

    if is_empty_chat {
        top_region = top_region.items_center().justify_end().px_4().pb_3().child(
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Quick side questions without polluting the main chat context."),
        );
    } else {
        top_region = top_region.child(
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
        );
    }

    let mut root = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(top_region)
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_4()
                .pb_4()
                .pt_2()
                .flex()
                .justify_center()
                .child(side_composer),
        );

    if geom.bottom_flex_grow > 0.001 {
        let mut bottom_spacer = div().w_full().min_w_0().min_h_0().flex_basis(px(0.0));
        bottom_spacer.style().flex_grow = Some(geom.bottom_flex_grow);
        root = root.child(bottom_spacer);
    }

    root.into_any_element()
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
        .text_size(px(font_size::TRIGGER))
        .text_color(ThemeTokens::color(fg))
        .child(label)
}

fn short_branch_ref(full: &str) -> &str {
    full.strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/remotes/"))
        .unwrap_or(full)
}

/// Opens or closes one file of the Review list, and asks for its diff.
pub(super) fn toggle_change_file(app: &mut ZealGuiApp, tab_id: u64, branch_mode: bool, path: &str) {
    let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) else {
        return;
    };
    let list = if branch_mode {
        &mut diffs.branch.list
    } else {
        &mut diffs.changes
    };
    if !list.toggle_expand(path) {
        return;
    }
    let cmd = if branch_mode {
        app.state
            .request_branch_changes(tab_id, Some(path.to_string()))
    } else {
        Some(app.state.request_changes(Some(path.to_string())))
    };
    if let Some(cmd) = cmd {
        app.send(cmd);
    }
}

fn side_chat_mention_targets(app: &ZealGuiApp) -> Vec<(u64, String)> {
    app.state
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
        .collect()
}

/// Shared `@Main` / `@Side` mention buttons used by both the Files code viewer and Review diffs.
fn render_mention_attach_buttons(
    id_prefix: &'static str,
    tab_id: u64,
    mention: String,
    side_chat_targets: Option<&[(u64, String)]>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let m_main = mention.clone();
    let mut group = div().flex().items_center().gap_1().child(
        div()
            .id((id_prefix, tab_id * 1000 + 1))
            .cursor_pointer()
            .tab_index(0)
            .focus(super::provider_login::focus_style(tokens))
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
                if !app.state.composer_text.is_empty() && !app.state.composer_text.ends_with(' ') {
                    app.state.composer_text.push(' ');
                }
                app.state.composer_text.push_str(&m_main);
                app.state.composer_text.push(' ');
                app.state.composer_selection = None;
                app.state.focus_composer();
                cx.notify();
            })),
    );
    let Some(side_chat_targets) = side_chat_targets else {
        return group.into_any_element();
    };
    if side_chat_targets.len() > 1 {
        for (target_id, label) in side_chat_targets {
            let target_id = *target_id;
            let m_side = mention.clone();
            group = group.child(
                div()
                    .id((id_prefix, tab_id * 1000 + 10 + target_id))
                    .cursor_pointer()
                    .tab_index(0)
                    .focus(super::provider_login::focus_style(tokens))
                    .tooltip(text_tooltip(
                        format!("Attach selected lines to {}", label.trim_start_matches('@')),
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
                        if let Some(side) = app.state.right_pane.side_mut(target_id) {
                            if !side.draft.is_empty() && !side.draft.ends_with(' ') {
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
                .id((id_prefix, tab_id * 1000 + 2))
                .cursor_pointer()
                .tab_index(0)
                .focus(super::provider_login::focus_style(tokens))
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
    group.into_any_element()
}

/// Pinned contextual bar above the virtualized Review list when diff lines are selected.
fn render_review_selection_bar(
    app: &ZealGuiApp,
    tab_id: u64,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<gpui::AnyElement> {
    let diffs = app.state.right_pane.diffs(tab_id)?;
    let (path, lo, hi) = diffs.selected_diff_selection()?;
    let copy_text = diffs.selected_diff_text()?;
    let line_count = hi - lo + 1;
    let (main_reads_it, side_reads_it) = diffs.mention_targets();
    let mention = diffs.selected_diff_mention().filter(|_| main_reads_it);
    let side_targets = side_reads_it.then(|| side_chat_mention_targets(app));
    let clean_path = sanitize_single_line(path);
    let name = clean_path
        .rsplit_once('/')
        .map_or(clean_path.as_str(), |(_, n)| n);
    let summary = if line_count == 1 {
        format!("{} · 1 line selected", middle_elide(name, 26))
    } else {
        format!("{} · {line_count} lines selected", middle_elide(name, 26))
    };

    Some(
        div()
            .id(("review-selection-bar", tab_id))
            .flex_shrink_0()
            .px_2p5()
            .py_1()
            .border_b_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .bg(ThemeTokens::color(tokens.surface_subtle))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_1p5()
            .child(
                div()
                    .id(("review-selection-summary", tab_id))
                    .min_w_0()
                    .truncate()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .tooltip(text_tooltip(clean_path, tokens))
                    .child(summary),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id(("review-copy-lines", tab_id))
                            .cursor_pointer()
                            .tab_index(0)
                            .focus(super::provider_login::focus_style(tokens))
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(radius::TRIGGER))
                            .bg(ThemeTokens::color(tokens.surface_raised))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                            .text_size(px(font_size::TRIGGER))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .tooltip(text_tooltip("Copy selected lines (Ctrl+C)", tokens))
                            .child("Copy")
                            .on_click(cx.listener(move |_app, _ev, _w, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                            })),
                    )
                    .when_some(mention, |bar, mention| {
                        bar.child(render_mention_attach_buttons(
                            "review-attach-mention",
                            tab_id,
                            mention,
                            side_targets.as_deref(),
                            tokens,
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .id(("review-clear-selection", tab_id))
                            .cursor_pointer()
                            .tab_index(0)
                            .focus(super::provider_login::focus_style(tokens))
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded(px(radius::TRIGGER))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .tooltip(text_tooltip("Clear selection", tokens))
                            .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
                                    diffs.clear_diff_selection();
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .into_any_element(),
    )
}

fn apply_block_edge(el: gpui::Div, edge: DiffBlockEdge) -> gpui::Div {
    el.when(edge.first, |el| el.rounded_t(px(radius::ROW)))
        .when(edge.last, |el| el.rounded_b(px(radius::ROW)))
}

fn finding_color(severity: ReviewSeverity, tokens: &ThemeTokens) -> u32 {
    match severity {
        ReviewSeverity::Critical => tokens.danger,
        ReviewSeverity::Warning => tokens.warning,
        ReviewSeverity::Info => tokens.accent_text,
    }
}

/// Renders the virtualized flat Review list via `uniform_list`, matching the Files code viewer's
/// syntax highlighting, gutters, wrapping/horizontal scrolling, and selection behavior.
#[allow(clippy::too_many_arguments)]
fn render_virtualized_review_list(
    app: &mut ZealGuiApp,
    tab_id: u64,
    mode: ReviewListMode,
    pane_width: f32,
    review_rows: std::sync::Arc<ReviewRows>,
    wrap_lines: bool,
    line_numbers: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let row_height = app.state.appearance.mono_row_height_px().max(
        if app.state.appearance.density.is_compact() {
            24.0
        } else {
            26.0
        },
    );
    let cell = app.code_cell_width;
    let scroll_key = (tab_id, mode);
    let (scroll_handle, prev_rows) = app
        .review_list_scrolls
        .entry(scroll_key)
        .or_insert_with(|| (gpui::UniformListScrollHandle::new(), None));

    // Anchor vertical scroll and keyboard focus when rows change (e.g. async loads or re-wrap).
    if let Some(prev) = prev_rows.as_ref()
        && !std::sync::Arc::ptr_eq(prev, &review_rows)
    {
        let base = scroll_handle.0.borrow().base_handle.clone();
        let offset = base.offset();
        if offset.y < px(0.0) {
            let scrolled_y = f32::from(-offset.y);
            let top_idx = (scrolled_y / row_height).floor() as usize;
            let sub_px = scrolled_y - (top_idx as f32) * row_height;
            match anchored_review_scroll_index(&prev.rows, &review_rows.rows, top_idx) {
                Some(new_idx) if new_idx != top_idx => {
                    base.set_offset(point(
                        offset.x,
                        px(-((new_idx as f32) * row_height + sub_px)),
                    ));
                }
                Some(_) => {}
                None => {
                    base.set_offset(point(px(0.0), px(0.0)));
                }
            }
        }
        if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
            if let Some(cur) = diffs.focused_row {
                diffs.focused_row =
                    anchored_review_scroll_index(&prev.rows, &review_rows.rows, cur);
            }
            diffs.clamp_review_focus(&review_rows.rows);
        }
    }
    *prev_rows = Some(std::sync::Arc::clone(&review_rows));

    let unwrapped_min_w = (!wrap_lines)
        .then_some(review_rows.widest_diff_cols)
        .flatten()
        .map(|cols| cols as f32 * cell + DIFF_LINE_HORIZONTAL_PADDING);
    let measure_row = (!wrap_lines)
        .then_some(review_rows.measure_row)
        .flatten()
        .filter(|_| unwrapped_min_w.is_some());
    {
        let base = scroll_handle.0.borrow().base_handle.clone();
        let offset = base.offset();
        match unwrapped_min_w {
            None => {
                if offset.x != px(0.0) {
                    base.set_offset(point(px(0.0), offset.y));
                }
            }
            Some(min_w) => {
                let viewport_w = scroll_handle
                    .0
                    .borrow()
                    .last_item_size
                    .map(|s| f32::from(s.item.width))
                    .filter(|w| *w > 0.0)
                    .unwrap_or(pane_width);
                let min_x = -(min_w - viewport_w).max(0.0);
                if f32::from(offset.x) < min_x {
                    base.set_offset(point(px(min_x), offset.y));
                }
            }
        }
    }

    let scroll_handle = scroll_handle.clone();
    let scroll_handle_for_items = scroll_handle.clone();
    let row_count = review_rows.rows.len();
    let can_scroll_x = measure_row.is_some();
    let branch_mode = mode == ReviewListMode::Branch;
    let tokens_copy = *tokens;
    let list_id = match mode {
        ReviewListMode::WorkingTree => tab_id * 3,
        ReviewListMode::Branch => tab_id * 3 + 1,
        ReviewListMode::Worktree => tab_id * 3 + 2,
    };

    let list = uniform_list(
        ("review-virtual-list", list_id),
        row_count,
        cx.processor(move |app, range: std::ops::Range<usize>, window, cx| {
            let mono_family = app.state.appearance.mono_font_family();
            let mono_px = app.state.appearance.mono_px();
            let cell = app.code_cell_width;
            let theme_mode = app.state.theme_mode;
            let list_is_focused = app.review_list_focus.is_focused(window);
            let focused_row = app
                .state
                .right_pane
                .diffs(tab_id)
                .and_then(|d| d.focused_row);
            let (scroll_x_shift, viewport_w) = if can_scroll_x {
                let state = scroll_handle_for_items.0.borrow();
                let sx = f32::from(state.base_handle.offset().x);
                let vw = state
                    .last_item_size
                    .map(|s| f32::from(s.item.width))
                    .filter(|w| *w > 0.0)
                    .unwrap_or(pane_width);
                ((-sx).max(0.0), vw)
            } else {
                (0.0, pane_width)
            };

            let pin_to_viewport = |el: gpui::Div| {
                if can_scroll_x {
                    el.ml(px(scroll_x_shift)).w(px(viewport_w)).flex_shrink_0()
                } else {
                    el.w_full()
                }
            };

            range
                .filter_map(|idx| review_rows.rows.get(idx).map(|row| (idx, row)))
                .map(|(idx, row)| {
                    let is_kb_focused = list_is_focused && focused_row == Some(idx);
                    match row {
                        ReviewRow::Notice {
                            full_text,
                            text,
                            tone,
                            ..
                        } => {
                            let color = match tone {
                                ReviewNoteTone::Muted => tokens_copy.text_secondary,
                                ReviewNoteTone::Warning => tokens_copy.warning,
                            };
                            pin_to_viewport(
                                div()
                                    .h(px(row_height))
                                    .px_2p5()
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .id(("review-notice-row", idx))
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(color))
                                            .tooltip(text_tooltip(full_text.clone(), &tokens_copy))
                                            .child(text.clone()),
                                    ),
                            )
                            .into_any_element()
                        }
                        ReviewRow::FileNote {
                            full_text,
                            text,
                            tone,
                            ..
                        } => {
                            let color = match tone {
                                ReviewNoteTone::Muted => tokens_copy.text_secondary,
                                ReviewNoteTone::Warning => tokens_copy.warning,
                            };
                            pin_to_viewport(
                                div()
                                    .h(px(row_height))
                                    .px_2p5()
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .id(("review-note-row", idx))
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(color))
                                            .tooltip(text_tooltip(full_text.clone(), &tokens_copy))
                                            .child(text.clone()),
                                    ),
                            )
                            .into_any_element()
                        }
                        ReviewRow::Finding {
                            finding,
                            full_text,
                            text,
                            edge,
                            ..
                        } => {
                            let color = finding_color(finding.severity, &tokens_copy);
                            let inner = apply_block_edge(
                                div()
                                    .w_full()
                                    .h_full()
                                    .px_2()
                                    .bg(ThemeTokens::color(tokens_copy.bg_surface_elevated))
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .id(("review-finding-row", idx))
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(color))
                                            .tooltip(text_tooltip(full_text.clone(), &tokens_copy))
                                            .child(text.clone()),
                                    ),
                                *edge,
                            );
                            pin_to_viewport(div().h(px(row_height)).flex().child(inner))
                                .into_any_element()
                        }
                        ReviewRow::ChangeFile {
                            file_idx,
                            entry: file,
                            expanded: is_expanded,
                        } => {
                            let can_expand = has_inline_diff(file);
                            let path = sanitize_single_line(&file.path);
                            let (parent, name) =
                                path.rsplit_once('/').unwrap_or(("", path.as_str()));
                            let (_, status_color) = change_status_meta(file.kind, &tokens_copy);
                            let status = match file.kind {
                                ChangeFileKind::Modified => None,
                                ChangeFileKind::Added => Some("new"),
                                ChangeFileKind::Deleted => Some("deleted"),
                                ChangeFileKind::Renamed => Some("renamed"),
                                ChangeFileKind::Conflicted => Some("conflict"),
                            };
                            let mut tip = match &file.old_path {
                                Some(old) => format!("{} → {path}", sanitize_single_line(old)),
                                None => path.clone(),
                            };
                            if !branch_mode {
                                tip.push_str(" · ");
                                tip.push_str(attribution_label(file.attribution));
                            }
                            if !can_expand {
                                tip.push_str(" · No inline diff");
                            }
                            let counts = if let Some(reason) = file.unavailable {
                                small_review_pill(
                                    unavailable_label(reason),
                                    tokens_copy.warning,
                                    &tokens_copy,
                                )
                                .into_any_element()
                            } else {
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .gap_1p5()
                                    .font_family(mono_family)
                                    .text_size(px(font_size::TRIGGER))
                                    .when_some(file.added_lines, |el, added| {
                                        el.child(
                                            div()
                                                .text_color(ThemeTokens::color(tokens_copy.success))
                                                .child(format!("+{added}")),
                                        )
                                    })
                                    .when_some(file.removed_lines, |el, removed| {
                                        el.child(
                                            div()
                                                .text_color(ThemeTokens::color(tokens_copy.danger))
                                                .child(format!("−{removed}")),
                                        )
                                    })
                                    .into_any_element()
                            };
                            let muted = |text: &'static str| {
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens_copy.text_secondary))
                                    .child(text)
                            };
                            let path_for_click = file.path.clone();
                            let row_el = div()
                                .id(("review-file-row", *file_idx))
                                .w_full()
                                .h_full()
                                .px_1p5()
                                .rounded(px(radius::ROW))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .when(*is_expanded, |el| {
                                    el.bg(ThemeTokens::color(tokens_copy.surface_subtle))
                                })
                                .when(is_kb_focused, |el| {
                                    el.border_1()
                                        .border_color(ThemeTokens::color(tokens_copy.border_focus))
                                        .bg(ThemeTokens::color(tokens_copy.bg_pill))
                                })
                                .hover(|s| s.bg(ThemeTokens::color(tokens_copy.surface_row_hover)))
                                .tooltip(text_tooltip(tip, &tokens_copy))
                                .when(can_expand, |el| {
                                    el.cursor_pointer().on_click(cx.listener(
                                        move |app, _ev, _w, cx| {
                                            toggle_change_file(
                                                app,
                                                tab_id,
                                                branch_mode,
                                                &path_for_click,
                                            );
                                            cx.notify();
                                        },
                                    ))
                                })
                                .child(lucide_icon(Icon::FileText, 13.0, status_color))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                        .child(middle_elide(name, 34)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens_copy.text_secondary))
                                        .child(parent.to_string()),
                                )
                                .children(status.map(muted))
                                .when(file.index_only, |el| el.child(muted("index only")))
                                .child(counts)
                                // Rows without a diff keep the chevron's space, so that counts line up.
                                .child(div().w(px(12.0)).flex_shrink_0().when(can_expand, |el| {
                                    el.child(lucide_icon(
                                        if *is_expanded {
                                            Icon::ChevronDown
                                        } else {
                                            Icon::ChevronRight
                                        },
                                        12.0,
                                        tokens_copy.text_secondary,
                                    ))
                                }));
                            pin_to_viewport(div().h(px(row_height)).flex().child(row_el))
                                .into_any_element()
                        }
                        ReviewRow::WorktreeFile {
                            file_idx,
                            path: raw_path,
                            status: file_status,
                            added,
                            removed,
                            total_hunks,
                            findings_count,
                            expanded: is_expanded,
                        } => {
                            let path = reveal_hidden_characters(raw_path);
                            let (parent, name) =
                                path.rsplit_once('/').unwrap_or(("", path.as_str()));
                            let (status, status_color) = match file_status {
                                FileDiffStatus::Added => (Some("new"), tokens_copy.success),
                                FileDiffStatus::Modified => (None, tokens_copy.accent_text),
                                FileDiffStatus::Deleted => (Some("deleted"), tokens_copy.danger),
                            };
                            let (accepted_hunks, merged_hunks) = app
                                .state
                                .right_pane
                                .diffs(tab_id)
                                .and_then(|d| {
                                    d.files.iter().find(|f| f.path == *raw_path).map(|f| {
                                        let acc = f
                                            .hunks
                                            .iter()
                                            .filter(|h| d.is_hunk_accepted(&h.id))
                                            .count();
                                        let mrg = f
                                            .hunks
                                            .iter()
                                            .filter(|h| d.is_hunk_merged(&h.id))
                                            .count();
                                        (acc, mrg)
                                    })
                                })
                                .unwrap_or((0, 0));
                            // Visible while collapsed, because these hunks merge even if the file was never opened.
                            let selection = (*total_hunks > 0).then(|| {
                                if merged_hunks == *total_hunks {
                                    "merged".to_string()
                                } else {
                                    format!("{accepted_hunks}/{total_hunks} selected")
                                }
                            });
                            let path_for_click = raw_path.clone();
                            let row_el = div()
                                .id(("review-wt-file-row", *file_idx))
                                .w_full()
                                .h_full()
                                .px_1p5()
                                .rounded(px(radius::ROW))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .cursor_pointer()
                                .when(*is_expanded, |el| {
                                    el.bg(ThemeTokens::color(tokens_copy.surface_subtle))
                                })
                                .when(is_kb_focused, |el| {
                                    el.border_1()
                                        .border_color(ThemeTokens::color(tokens_copy.border_focus))
                                        .bg(ThemeTokens::color(tokens_copy.bg_pill))
                                })
                                .hover(|s| s.bg(ThemeTokens::color(tokens_copy.surface_row_hover)))
                                .tooltip(text_tooltip(path.clone(), &tokens_copy))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
                                        diffs.toggle_worktree_expand(&path_for_click);
                                        cx.notify();
                                    }
                                }))
                                .child(lucide_icon(Icon::FileText, 13.0, status_color))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                        .child(middle_elide(name, 34)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens_copy.text_secondary))
                                        .child(parent.to_string()),
                                )
                                .children(status.map(|label| {
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens_copy.text_secondary))
                                        .child(label)
                                }))
                                .children(selection.map(|label| {
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens_copy.text_secondary))
                                        .child(label)
                                }))
                                .when(*findings_count > 0, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens_copy.warning))
                                            .child(if *findings_count == 1 {
                                                "1 finding".to_string()
                                            } else {
                                                format!("{findings_count} findings")
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .gap_1p5()
                                        .font_family(mono_family)
                                        .text_size(px(font_size::TRIGGER))
                                        .child(
                                            div()
                                                .text_color(ThemeTokens::color(tokens_copy.success))
                                                .child(format!("+{added}")),
                                        )
                                        .child(
                                            div()
                                                .text_color(ThemeTokens::color(tokens_copy.danger))
                                                .child(format!("−{removed}")),
                                        ),
                                )
                                .child(div().w(px(12.0)).flex_shrink_0().child(lucide_icon(
                                    if *is_expanded {
                                        Icon::ChevronDown
                                    } else {
                                        Icon::ChevronRight
                                    },
                                    12.0,
                                    tokens_copy.text_secondary,
                                )));
                            pin_to_viewport(div().h(px(row_height)).flex().child(row_el))
                                .into_any_element()
                        }
                        ReviewRow::HunkHeader {
                            file_idx,
                            hunk_idx,
                            hunk_id,
                            text,
                            interactive,
                            edge,
                            ..
                        } => {
                            let inner = if *interactive {
                                let (merged, accepted) = app
                                    .state
                                    .right_pane
                                    .diffs(tab_id)
                                    .map(|d| {
                                        (d.is_hunk_merged(hunk_id), d.is_hunk_accepted(hunk_id))
                                    })
                                    .unwrap_or((false, false));
                                let (mark, color) = if merged {
                                    ("merged", tokens_copy.success)
                                } else if accepted {
                                    ("[x]", tokens_copy.accent_text)
                                } else {
                                    ("[ ]", tokens_copy.text_muted)
                                };
                                let hunk_id = hunk_id.clone();
                                apply_block_edge(
                                    div()
                                        .w_full()
                                        .h_full()
                                        .bg(ThemeTokens::color(tokens_copy.bg_pill))
                                        .overflow_hidden(),
                                    *edge,
                                )
                                .child(
                                    div()
                                        .id(("review-diff-hunk", (*file_idx << 16) | *hunk_idx))
                                        .size_full()
                                        .px_2()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .font_family(mono_family)
                                        .text_size(px(mono_px))
                                        .when(!merged, |el| {
                                            el.cursor_pointer()
                                                .when(is_kb_focused, |el| {
                                                    el.border_1().border_color(ThemeTokens::color(
                                                        tokens_copy.border_focus,
                                                    ))
                                                })
                                                .tooltip(text_tooltip(
                                                    "Toggle hunk for merge",
                                                    &tokens_copy,
                                                ))
                                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                    if let Some(diffs) =
                                                        app.state.right_pane.diffs_mut(tab_id)
                                                    {
                                                        diffs.toggle_hunk(&hunk_id);
                                                    }
                                                    cx.notify();
                                                }))
                                        })
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(ThemeTokens::color(color))
                                                .child(mark),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(ThemeTokens::color(
                                                    tokens_copy.text_secondary,
                                                ))
                                                .child(text.clone()),
                                        ),
                                )
                            } else {
                                apply_block_edge(
                                    div()
                                        .w_full()
                                        .h_full()
                                        .px_2()
                                        .bg(ThemeTokens::color(tokens_copy.bg_code))
                                        .flex()
                                        .items_center()
                                        .font_family(mono_family)
                                        .text_size(px(mono_px))
                                        .text_color(ThemeTokens::color(tokens_copy.text_secondary))
                                        .child(div().min_w_0().truncate().child(text.clone())),
                                    *edge,
                                )
                            };
                            // Used as `with_width_from_item` in horizontal-scroll mode: the outer
                            // container carries `min_w(unwrapped_min_w)` so GPUI measures exact scroll
                            // width from this tiny row without shaping huge diff lines, while the
                            // absolutely positioned child stays pinned to the visible viewport.
                            if let Some(min_w) = unwrapped_min_w {
                                div()
                                    .relative()
                                    .h(px(row_height))
                                    .min_w(px(min_w))
                                    .child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .left(px(scroll_x_shift))
                                            .w(px(viewport_w))
                                            .h_full()
                                            .flex()
                                            .child(inner),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .w_full()
                                    .h(px(row_height))
                                    .flex()
                                    .child(inner)
                                    .into_any_element()
                            }
                        }
                        ReviewRow::DiffLine {
                            file_path,
                            line_row,
                            part,
                            old_line,
                            new_line,
                            kind,
                            text,
                            gutter_digits,
                            edge,
                            ..
                        } => {
                            let continued = *part > 0;
                            let (sign, sign_color, tint) = match kind {
                                DiffLineKind::Add => {
                                    ("+", tokens_copy.success, Some(tokens_copy.success))
                                }
                                DiffLineKind::Remove => {
                                    ("−", tokens_copy.danger, Some(tokens_copy.danger))
                                }
                                DiffLineKind::Context => (" ", tokens_copy.text_muted, None),
                            };
                            let selected =
                                app.state
                                    .right_pane
                                    .diffs(tab_id)
                                    .is_some_and(|d| match mode {
                                        ReviewListMode::Branch => {
                                            d.branch.list.is_line_selected(file_path, *line_row)
                                        }
                                        ReviewListMode::WorkingTree => {
                                            d.changes.is_line_selected(file_path, *line_row)
                                        }
                                        ReviewListMode::Worktree => {
                                            d.is_worktree_line_selected(file_path, *line_row)
                                        }
                                    });
                            let gutter_w = (*gutter_digits + 1) as f32 * cell;
                            let lang = SyntaxLang::from_path(Some(file_path));
                            let highlights = if should_highlight_diff_line(text) {
                                highlight_code_line(text, lang, theme_mode)
                            } else {
                                Vec::new()
                            };
                            let code_el = {
                                let base = div()
                                    .map(|el| {
                                        if wrap_lines {
                                            el.flex_1().min_w_0().overflow_hidden()
                                        } else {
                                            el.flex_shrink_0()
                                        }
                                    })
                                    .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                    .whitespace_nowrap();
                                if highlights.is_empty() {
                                    base.child(text.clone()).into_any_element()
                                } else {
                                    base.child(
                                        StyledText::new(text.clone()).with_highlights(highlights),
                                    )
                                    .into_any_element()
                                }
                            };
                            let path_for_click = file_path.clone();
                            let target_row = *line_row;
                            let line_div = div()
                                .id(("review-diff-line", idx))
                                .cursor_pointer()
                                .w_full()
                                .h_full()
                                .px_1()
                                .flex()
                                .items_center()
                                .font_family(mono_family)
                                .text_size(px(mono_px))
                                .when_some(tint, |el, color| {
                                    el.bg(ThemeTokens::color(diff_tint(color)))
                                })
                                .when(selected, |el| {
                                    el.bg(ThemeTokens::color(tokens_copy.accent_soft))
                                })
                                .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, _w, cx| {
                                    if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
                                        match mode {
                                            ReviewListMode::Branch => {
                                                diffs.branch.list.select_line(
                                                    &path_for_click,
                                                    target_row,
                                                    ev.modifiers().shift,
                                                );
                                            }
                                            ReviewListMode::WorkingTree => {
                                                diffs.changes.select_line(
                                                    &path_for_click,
                                                    target_row,
                                                    ev.modifiers().shift,
                                                );
                                            }
                                            ReviewListMode::Worktree => {
                                                diffs.select_worktree_line(
                                                    &path_for_click,
                                                    target_row,
                                                    ev.modifiers().shift,
                                                );
                                            }
                                        }
                                        cx.notify();
                                    }
                                }))
                                .when(line_numbers, |el| {
                                    let old_str = if continued {
                                        String::new()
                                    } else {
                                        old_line.map(|n| n.to_string()).unwrap_or_default()
                                    };
                                    let new_str = if continued {
                                        String::new()
                                    } else {
                                        new_line.map(|n| n.to_string()).unwrap_or_default()
                                    };
                                    el.child(
                                        div()
                                            .w(px(gutter_w))
                                            .flex_none()
                                            .text_right()
                                            .pr(px(cell * 0.75))
                                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                            .child(old_str),
                                    )
                                    .child(
                                        div()
                                            .w(px(gutter_w))
                                            .flex_none()
                                            .text_right()
                                            .pr(px(cell * 0.75))
                                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                            .child(new_str),
                                    )
                                })
                                .child(
                                    div()
                                        .w(px(2.0 * cell))
                                        .flex_none()
                                        .text_color(ThemeTokens::color(sign_color))
                                        .child(if continued { " " } else { sign }),
                                )
                                .child(code_el);

                            let surface = apply_block_edge(
                                div()
                                    .flex_1()
                                    .h_full()
                                    .bg(ThemeTokens::color(tokens_copy.bg_code))
                                    .when(wrap_lines, |el| el.overflow_hidden()),
                                *edge,
                            )
                            .child(line_div);

                            div()
                                .w_full()
                                .when_some(unwrapped_min_w, |el, min_w| el.min_w(px(min_w)))
                                .h(px(row_height))
                                .flex()
                                .child(surface)
                                .into_any_element()
                        }
                    }
                })
                .collect()
        }),
    )
    .track_scroll(scroll_handle)
    .when_some(measure_row, |list, row_idx| {
        list.with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .with_width_from_item(Some(row_idx))
    })
    .flex_1()
    .min_h_0()
    .w_full()
    .py_1();

    let is_active_review_tab = app.state.right_pane.active_diffs_tab_id() == Some(tab_id);
    div()
        .when(is_active_review_tab, |el| {
            el.track_focus(&app.review_list_focus)
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .px_1()
        .flex()
        .flex_col()
        .child(list)
        .into_any_element()
}

/// The full-row background of an added or removed line, light enough for syntax colors.
fn diff_tint(color: u32) -> u32 {
    (color & 0xFFFF_FF00) | 0x1F
}

#[allow(clippy::too_many_arguments)]
fn render_changes_empty_or_status(
    app: &ZealGuiApp,
    tab_id: u64,
    branch_mode: bool,
    list: &ChangesList,
    empty_base_label: &str,
    has_wt: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<gpui::AnyElement> {
    match &list.state {
        Some(ChangesViewState::Pending { message }) => Some(
            div()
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
        ),
        Some(ChangesViewState::Unavailable { reason }) => Some(
            div()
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
                        .child(app.state.shown(&sanitize_single_line(reason))),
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
                            .tab_index(0)
                            .focus(super::provider_login::focus_style(tokens))
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    if branch_mode {
                                        if let Some(cmd) =
                                            app.state.request_branch_changes(tab_id, None)
                                        {
                                            app.send(cmd);
                                        }
                                    } else {
                                        let cmd = app.state.request_changes(None);
                                        app.send(cmd);
                                    }
                                    cx.notify();
                                },
                            )),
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
        ),
        Some(ChangesViewState::Summary { files, partial }) if files.is_empty() && !*partial => {
            Some(
                div()
                    .flex_1()
                    .px_2p5()
                    .py_4()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(if branch_mode {
                        format!("No differences from {empty_base_label}")
                    } else {
                        "No uncommitted changes".to_string()
                    })
                    .into_any_element(),
            )
        }
        Some(ChangesViewState::Summary { .. }) => None,
        None => Some(
            div()
                .flex_1()
                .p_3()
                .child(if branch_mode {
                    super::Loading::inline(
                        "Loading branch comparison…",
                        tokens,
                        app.state.appearance.reduced_motion,
                    )
                    .into_any_element()
                } else if has_wt {
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("No diff changes in this worktree yet.")
                        .into_any_element()
                } else {
                    super::Loading::inline(
                        "Loading checkout changes…",
                        tokens,
                        app.state.appearance.reduced_motion,
                    )
                    .into_any_element()
                })
                .into_any_element(),
        ),
    }
}

fn header_icon_button(
    id: &'static str,
    icon: Icon,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .w(px(26.0))
        .h(px(26.0))
        .rounded(px(radius::TRIGGER))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .flex()
        .items_center()
        .justify_center()
        .child(lucide_icon(icon, 13.5, tokens.text_secondary))
}

/// The Link PR form under the Review header.
fn render_link_pr_form(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Stateful<gpui::Div> {
    let can_confirm = app.state.link_pr_preview.is_some();
    let input_display = if app.state.link_pr_input.is_empty() {
        "https://github.com/owner/repo/pull/123 or #123".to_string()
    } else {
        app.state.link_pr_input.clone()
    };
    let input_color = if app.state.link_pr_input.is_empty() {
        tokens.text_secondary
    } else {
        tokens.text_primary
    };

    let mut form = div()
        .id("review-link-pr-form")
        .mx_2p5()
        .mb_1p5()
        .on_click(cx.listener(|app, _ev, _w, cx| {
            // Back from the composer: the form takes the keys again.
            if app.state.link_pr_open {
                app.state.input_focus = InputFocus::LinkPrInput;
                cx.notify();
            }
        }))
        .rounded_lg()
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_focus))
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Link a GitHub pull request to this chat"),
        )
        .child(
            div()
                .id("review-link-pr-input")
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.surface_input_subtle))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .text_xs()
                .text_color(ThemeTokens::color(input_color))
                .child(input_display),
        );

    if let Some(preview) = &app.state.link_pr_preview {
        form = form.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.accent_text))
                .child(format!(
                    "Preview: {} #{}",
                    app.state
                        .shown_name(&format!("{}/{}", preview.owner, preview.repo)),
                    preview.number
                )),
        );
    } else if let Some(err) = &app.state.link_pr_error {
        form = form.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.danger))
                .child(err.clone()),
        );
    } else {
        form = form.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("Paste a canonical GitHub HTTPS pull URL or a positive PR number. Press Enter to confirm or Escape to cancel."),
        );
    }

    form = form.child(
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("review-link-pr-confirm")
                    .cursor_pointer()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(if can_confirm {
                        tokens.accent
                    } else {
                        tokens.surface_subtle
                    }))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(if can_confirm {
                        tokens.surface_chrome
                    } else {
                        tokens.text_secondary
                    }))
                    .child("Save link")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if let Some(cmd) = app.state.confirm_link_pr() {
                            app.send(cmd);
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("review-link-pr-cancel")
                    .cursor_pointer()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Cancel")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.close_link_pr();
                        cx.notify();
                    })),
            ),
    );

    form
}

/// The Review header's overflow menu: pull request actions and checkout details.
/// Opening it sends nothing.
fn render_review_menu(
    app: &ZealGuiApp,
    tab_id: u64,
    checkout: Option<&(String, &'static str, Option<String>, String)>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    let heading = |text: String| {
        div()
            .px_2()
            .pt_1()
            .truncate()
            .text_size(px(font_size::TRIGGER))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child(text)
    };
    let item = |id: &'static str, label: &'static str| {
        div()
            .id(id)
            .cursor_pointer()
            .h(px(28.0))
            .flex_shrink_0()
            .px_2()
            .rounded(px(radius::ROW))
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
            .tab_index(0)
            .focus(super::provider_login::focus_style(tokens))
            .flex()
            .items_center()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(label)
    };
    fn close(app: &mut ZealGuiApp, tab_id: u64, window: &mut gpui::Window) {
        if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
            diffs.header_menu = false;
        }
        app.focus_handle.focus(window);
    }
    let discovery = app.state.pull_discovery_enabled;
    // The real checkout, never the compared branch: pull request actions use this one.
    let head = app
        .state
        .right_pane
        .diffs(tab_id)
        .and_then(|d| d.visible_branch())
        .map(sanitize_single_line);
    let branch = head.as_deref().map(|b| middle_elide(b, 20));
    let compared = app
        .state
        .right_pane
        .diffs(tab_id)
        .filter(|d| d.branch.active)
        .and_then(|d| d.branch.branch.as_deref())
        .map(|b| sanitize_single_line(short_branch_ref(b)))
        .filter(|b| Some(b) != head.as_ref());
    let shared = match (&app.state.pull_origin, &branch) {
        (Some((owner, repo)), Some(branch)) => format!(
            "{} and branch {branch}",
            app.state.shown_name(&format!(
                "{}/{}",
                sanitize_single_line(owner),
                sanitize_single_line(repo)
            ))
        ),
        _ => "this repository and branch name".to_string(),
    };
    let note = |text: String, color: u32| {
        div()
            .px_2()
            .pb_1()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(color))
            .child(text)
    };

    let mut menu = div()
        .id("review-more-menu")
        .absolute()
        .top_full()
        .right_2()
        .w(px(260.0))
        .max_w_full()
        .p_1p5()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .shadow_md()
        .occlude()
        .flex()
        .flex_col()
        .gap_0p5()
        .on_mouse_down(MouseButton::Left, |_ev, _w, cx| cx.stop_propagation());

    if app.state.active_session_id.is_some() {
        menu = menu.child(heading(match &branch {
            Some(branch) => format!("Pull request for {branch}"),
            None => "Pull request".to_string(),
        }));
        if let Some(compared) = &compared {
            menu = menu.child(note(
                format!(
                    "Actions use the checkout, not the compared {}.",
                    middle_elide(compared, 28)
                ),
                tokens.warning,
            ));
        }
        for (idx, record) in app.state.pulls.iter().enumerate() {
            let key = record.link.key.clone();
            menu = menu.child(
                div()
                    .id(("review-open-pull", idx))
                    .cursor_pointer()
                    .h(px(28.0))
                    .flex_shrink_0()
                    .px_2()
                    .rounded(px(radius::ROW))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    .tab_index(0)
                    .focus(super::provider_login::focus_style(tokens))
                    .flex()
                    .items_center()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(format!("Open PR #{}", key.number))
                    .on_click(cx.listener(move |app, _ev, window, cx| {
                        close(app, tab_id, window);
                        app.open_pull_review(key.clone(), cx);
                    })),
            );
        }
        menu = menu.child(item("review-link-pr", "Link PR…").on_click(cx.listener(
            move |app, _ev, window, cx| {
                close(app, tab_id, window);
                app.state.open_link_pr();
                cx.notify();
            },
        )));
        menu = menu.child(if head.is_some() {
            item("review-prepare-pr", "Prepare PR").on_click(cx.listener(
                move |app, _ev, window, cx| {
                    close(app, tab_id, window);
                    app.open_prepare_pr(cx);
                },
            ))
        } else {
            item("review-prepare-pr-unavailable", "Prepare PR needs a branch")
                .cursor_default()
                .text_color(ThemeTokens::color(tokens.text_secondary))
        });
        if discovery || !app.state.pulls.is_empty() {
            menu = menu.child(item("review-refresh-pulls", "Refresh PR status").on_click(
                cx.listener(move |app, _ev, window, cx| {
                    close(app, tab_id, window);
                    let cmd = app.state.request_pulls(true);
                    app.send(cmd);
                    cx.notify();
                }),
            ));
        }
        menu = menu
            .child(
                item(
                    "review-discovery",
                    if discovery {
                        "Turn off branch discovery"
                    } else {
                        "Enable branch discovery"
                    },
                )
                .on_click(cx.listener(move |app, _ev, window, cx| {
                    close(app, tab_id, window);
                    if let Some(cmd) = app.state.set_pull_discovery_command(!discovery) {
                        app.send(cmd);
                        let req = app.state.request_pulls(false);
                        app.send(req);
                    }
                    cx.notify();
                })),
            )
            .child(note(
                if discovery {
                    format!("On: sends {shared} to GitHub (read-only).")
                } else {
                    format!("Enabling sends {shared} to GitHub (read-only).")
                },
                tokens.text_secondary,
            ));
    }
    let wrap_lines = app
        .state
        .right_pane
        .diffs(tab_id)
        .is_some_and(|d| d.wraps(&app.state.settings.parsed_config.files));
    menu = menu.child(heading("Display".to_string())).child(
        item(
            "review-wrap-toggle",
            if wrap_lines {
                "Disable line wrap (horizontal scroll)"
            } else {
                "Wrap long lines"
            },
        )
        .on_click(cx.listener(move |app, _ev, window, cx| {
            close(app, tab_id, window);
            let files_cfg = app.state.settings.parsed_config.files.clone();
            if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
                diffs.toggle_wrap(&files_cfg);
            }
            cx.notify();
        })),
    );
    if let Some((_, _, commit, path)) = checkout {
        menu = menu
            .child(heading(match commit {
                Some(commit) => format!("Checkout at {commit}"),
                None => "Checkout".to_string(),
            }))
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .font_family(app.state.appearance.mono_font_family())
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(path.clone()),
            );
    }
    deferred(menu).into_any_element()
}

fn render_diffs_tab(
    app: &mut ZealGuiApp,
    tab_id: u64,
    pane_width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let view = app.state.settings.parsed_config.files.clone();
    let total_cols = ((pane_width - DIFF_ROW_PADDING).max(0.0) / app.code_cell_width) as usize;
    let Some((review_mode, wrap_lines, review_rows)) =
        app.state.right_pane.diffs_mut(tab_id).map(|diffs| {
            let mode = diffs.active_review_mode();
            let wrap = diffs.wraps(&view);
            let rows = diffs.review_rows(total_cols, &view);
            (mode, wrap, rows)
        })
    else {
        return div().flex_1().into_any_element();
    };
    let line_numbers = view.line_numbers;

    // Pre-build the virtualized list when rows are active (needs `&mut app` for scroll anchoring).
    let list_el_virtual = {
        let needs_status = match review_mode {
            ReviewListMode::Worktree => false,
            ReviewListMode::WorkingTree => !matches!(
                app.state.right_pane.diffs(tab_id).and_then(|d| d.changes.state.as_ref()),
                Some(ChangesViewState::Summary { files, partial }) if !files.is_empty() || *partial
            ),
            ReviewListMode::Branch => !matches!(
                app.state.right_pane.diffs(tab_id).and_then(|d| d.branch.list.state.as_ref()),
                Some(ChangesViewState::Summary { files, partial }) if !files.is_empty() || *partial
            ),
        };
        if needs_status {
            None
        } else {
            Some(render_virtualized_review_list(
                app,
                tab_id,
                review_mode,
                pane_width,
                review_rows,
                wrap_lines,
                line_numbers,
                tokens,
                cx,
            ))
        }
    };

    let app = &*app;
    let Some(diffs) = app.state.right_pane.diffs(tab_id) else {
        return div().flex_1().into_any_element();
    };
    let branch_mode = diffs.branch.active;
    let has_wt = diffs.worktree_id.is_some();
    let show_worktree = diffs.shows_worktree_diff();
    let selection_bar = render_review_selection_bar(app, tab_id, tokens, cx);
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

    // The actual checkout (Working tree mode). Commit and full path are in the tooltip and menu.
    let checkout_facts = checkout.as_ref().map(|co| {
        let branch = if co.unborn {
            "Unborn branch".to_string()
        } else {
            co.branch
                .as_deref()
                .map(sanitize_single_line)
                .unwrap_or_else(|| "Detached HEAD".to_string())
        };
        let kind = match co.mode {
            CheckoutMode::Local => "Local checkout",
            CheckoutMode::Worktree => "Worktree checkout",
        };
        let commit = co
            .base_oid
            .as_deref()
            .map(|oid| oid.chars().take(7).collect::<String>());
        let path = app.state.shown_name(&sanitize_single_line(
            co.path
                .as_deref()
                .unwrap_or(app.state.workspace_root.as_str()),
        ));
        (branch, kind, commit, path)
    });
    let checkout_header =
        checkout_facts
            .as_ref()
            .filter(|_| !branch_mode)
            .map(|(branch, kind, commit, path)| {
                let tip = match commit {
                    Some(commit) => format!("Commit {commit} · {path}"),
                    None => path.clone(),
                };
                div()
                    .id("review-checkout-header")
                    .px_2p5()
                    .pb_1p5()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .tooltip(text_tooltip(tip, tokens))
                    .child(lucide_icon(Icon::GitBranch, 13.0, tokens.text_secondary))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(font_size::BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(branch.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(*kind),
                    )
            });
    let header_menu = diffs
        .header_menu
        .then(|| render_review_menu(app, tab_id, checkout_facts.as_ref(), tokens, cx));
    let shown_list = if branch_mode {
        &diffs.branch.list
    } else {
        &diffs.changes
    };
    let totals = if show_worktree {
        diffs.worktree_totals()
    } else {
        shown_list.totals().filter(|(files, ..)| *files > 0)
    };
    let index_only_count = if branch_mode || show_worktree {
        0
    } else {
        shown_list.index_only_count()
    };
    let any_expanded = if show_worktree {
        !diffs.worktree_expanded.is_empty()
    } else {
        !shown_list.expanded.is_empty()
    };
    let pull_badge = app.state.review_pull_badge(diffs.visible_branch());
    let pull_notice = app
        .state
        .pull_discovery_outcome
        .as_ref()
        .or_else(|| {
            let key = &pull_badge.as_ref()?.key;
            let record = app.state.pulls.iter().find(|r| r.link.key == *key)?;
            record.outcome.as_ref()
        })
        .and_then(super::chat::pull_outcome_message);
    let link_form = app
        .state
        .link_pr_open
        .then(|| render_link_pr_form(app, tokens, cx));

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
                    .text_size(px(font_size::TRIGGER))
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
                    0x0000_0000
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
                                .text_size(px(font_size::TRIGGER))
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
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(caption),
                ),
        )
    } else {
        None
    };

    let list_el = if let Some(virtual_list) = list_el_virtual {
        virtual_list
    } else {
        let active_list = if branch_mode {
            &diffs.branch.list
        } else {
            &diffs.changes
        };
        render_changes_empty_or_status(
            app,
            tab_id,
            branch_mode,
            active_list,
            &empty_base_label,
            has_wt,
            tokens,
            cx,
        )
        .unwrap_or_else(|| div().flex_1().into_any_element())
    };

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        // After a click the keys go back to the composer, or Enter would press the button again.
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|app, _ev: &gpui::MouseUpEvent, window, _cx| {
                app.focus_handle.focus(window);
            }),
        )
        // One compact header: comparison and totals left, actions right.
        .child(
            div()
                .relative()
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
                .when_some(totals, |bar, (files, added, removed)| {
                    bar.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(px(font_size::TRIGGER))
                            .child(
                                div()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(if files == 1 {
                                        "1 file".to_string()
                                    } else {
                                        format!("{files} files")
                                    }),
                            )
                            .child(
                                div()
                                    .font_family(mono_family)
                                    .text_color(ThemeTokens::color(tokens.success))
                                    .child(format!("+{added}")),
                            )
                            .child(
                                div()
                                    .font_family(mono_family)
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .child(format!("−{removed}")),
                            ),
                    )
                })
                .when(index_only_count > 0, |bar| {
                    bar.child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!("{index_only_count} index only")),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .justify_end()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .when_some(pull_badge, |bar, badge| {
                            let color = match badge.checks {
                                PullChecksState::Passed => tokens.success,
                                PullChecksState::Failed => tokens.danger,
                                PullChecksState::Pending => tokens.warning,
                                PullChecksState::Unavailable => tokens.text_secondary,
                            };
                            let key = badge.key;
                            bar.child(
                                div()
                                    .id("review-pull-badge")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .h(px(26.0))
                                    .px_1p5()
                                    .rounded(px(radius::TRIGGER))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .tab_index(0)
                                    .focus(super::provider_login::focus_style(tokens))
                                    .flex()
                                    .items_center()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(color))
                                    .tooltip(text_tooltip(
                                        format!(
                                            "Open checks and discussion of {} #{}",
                                            app.state.shown_name(&format!(
                                                "{}/{}",
                                                sanitize_single_line(&key.owner),
                                                sanitize_single_line(&key.repo)
                                            )),
                                            key.number
                                        ),
                                        tokens,
                                    ))
                                    .child(badge.label)
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.open_pull_review(key.clone(), cx);
                                    })),
                            )
                        })
                        .when(any_expanded, |bar| {
                            bar.child(
                                header_icon_button(
                                    "diff-collapse-all",
                                    Icon::ChevronsDownUp,
                                    tokens,
                                )
                                .tooltip(text_tooltip("Collapse all files", tokens))
                                .on_click(cx.listener(
                                    move |app, _ev, window, cx| {
                                        if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id)
                                        {
                                            if branch_mode {
                                                diffs.branch.list.collapse_all();
                                            } else if diffs.shows_worktree_diff() {
                                                diffs.collapse_all_worktree();
                                            } else {
                                                diffs.changes.collapse_all();
                                            }
                                        }
                                        // The button is gone now, so keys go back to the window.
                                        app.focus_handle.focus(window);
                                        cx.notify();
                                    },
                                )),
                            )
                        })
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
                                .tab_index(0)
                                .focus(super::provider_login::focus_style(tokens))
                                .child(lucide_icon(Icon::RotateCcw, 13.5, tokens.text_secondary))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    if branch_mode {
                                        if let Some(cmd) =
                                            app.state.request_branch_changes(tab_id, None)
                                        {
                                            app.send(cmd);
                                        }
                                    } else {
                                        let cmd = app.state.request_changes(None);
                                        app.send(cmd);
                                        if let Some(wt) = app.state.active_worktree_id.clone() {
                                            if let Some(diffs) =
                                                app.state.right_pane.diffs_mut(tab_id)
                                            {
                                                diffs.expect_worktree(Some(wt.clone()));
                                            }
                                            app.send(ClientCommand::GetWorktreeDiff {
                                                worktree_id: wt,
                                            });
                                        }
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            header_icon_button("diff-more", Icon::Ellipsis, tokens)
                                .tooltip(text_tooltip("Pull request and checkout details", tokens))
                                .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                                    cx.stop_propagation()
                                })
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    if let Some(diffs) = app.state.right_pane.diffs_mut(tab_id) {
                                        diffs.header_menu = !diffs.header_menu;
                                        diffs.branch.menu = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .children(header_menu),
        )
        .children(link_form)
        .when_some(checkout_header, |el, header| el.child(header))
        .when_some(branch_header, |el, header| el.child(header))
        .when_some(pull_notice, |el, msg| {
            el.child(
                div()
                    .px_2p5()
                    .pt_1p5()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(msg),
            )
        })
        .when(!branch_mode && has_wt, |el| {
            let bar = div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap_1p5()
                .px_2p5()
                .py_1();
            el.child({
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
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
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
                        })),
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
                                .filter(|f| f.hunks.iter().any(|h| diffs.is_hunk_accepted(&h.id)))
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
                            app.state
                                .request_confirmation(PendingConfirmation::DiscardWorktree {
                                    worktree_id,
                                });
                            cx.notify();
                        }
                    })),
                )
            })
        })
        .when(!branch_mode, |el| {
            el.when_some(diffs.last_merge_report.clone(), |el, report| {
                el.child(
                    div()
                        .px_2()
                        .py_1()
                        .bg(ThemeTokens::color(tokens.accent_soft))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(app.state.shown(&sanitize_single_line(&report))),
                )
            })
        })
        .when_some(selection_bar, |el, bar| el.child(bar))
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
    let view = app.state.settings.parsed_config.files.clone();
    let compact_density = app.state.appearance.density.is_compact();
    let line_numbers = view.line_numbers;
    let number_w = if line_numbers { LINE_NUMBER_WIDTH } else { 0.0 };
    let Some((explorer_open, compact_show_code, wrap_lines, has_open_file)) =
        app.state.right_pane.files(tab_id).map(|f| {
            (
                f.explorer_open,
                f.compact_show_code,
                f.wraps(&view),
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
        ((viewer_w - CODE_ROW_PADDING - number_w).max(0.0) / app.code_cell_width) as usize;

    let Some(rows) = app
        .state
        .right_pane
        .files_mut(tab_id)
        .map(|f| f.display_rows(code_cols.max(20), &view))
    else {
        return div().flex_1().into_any_element();
    };
    let file_scroll = app.file_scrolls.entry(tab_id).or_default();
    if let Some(line) = app
        .state
        .right_pane
        .files_mut(tab_id)
        .and_then(|f| f.reveal_line.take())
        && let Some(pos) = rows.iter().position(|row| row.line == line)
    {
        file_scroll.scroll_to_item(pos, gpui::ScrollStrategy::Center);
        if let Some(files) = app.state.right_pane.files(tab_id)
            && files.selected_lines.is_some()
        {
            let generation = files.generation;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let _ = this.update(cx, |app, cx| {
                    if let Some(files) = app.state.right_pane.files_mut(tab_id)
                        && files.generation == generation
                        && files.selected_lines == Some((line, line))
                    {
                        files.selected_lines = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
    let file_scroll = file_scroll.clone();
    let app = &*app;
    let Some(files) = app.state.right_pane.files(tab_id) else {
        return div().flex_1().into_any_element();
    };
    let side_chat_targets = side_chat_mention_targets(app);
    let tokens_copy = *tokens;

    let root_label = files
        .current_dir
        .as_deref()
        .map(sanitize_single_line)
        .unwrap_or_else(|| {
            app.state.shown_project(
                &app.state.workspace_root,
                &app.state
                    .left_pane
                    .project_display_name(&app.state.workspace_root),
            )
        });
    let has_parent = files.current_dir.is_some();
    let has_expanded = !files.expanded_dirs.is_empty();
    let tree_rows = files.flattened_tree();
    let tree_count = tree_rows.len();
    let active_open_path = files.open_path.clone();
    let more_entries = files.may_miss_entries();

    let explorer_panel = if show_explorer {
        let reduced_files = app.state.appearance.reduced_motion;
        let tree_body = if tree_count == 0 {
            div()
                .flex_1()
                .min_h_0()
                .px_3()
                .py_4()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(if files.pending_dirs.is_empty() {
                    "No files in folder".into_any_element()
                } else {
                    super::Loading::inline("Loading files…", tokens, reduced_files)
                        .key(format!("files-tree-{tab_id}"))
                        .text_size(font_size::CAPTION)
                        .into_any_element()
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
                                .h(px(if compact_density { 26.0 } else { 28.0 }))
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
                                        .text_size(px(font_size::BASE))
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
                                        super::Loading::inline("", &tokens_copy, reduced_files)
                                            .key(format!("files-dir-{tab_id}-{path}")),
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
                                        .text_size(px(font_size::BUTTON))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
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
                            .text_size(px(font_size::TRIGGER))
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
                            .text_size(px(font_size::BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(crumb_file),
                    )
                })
                .when(open_path.is_none(), |row| {
                    row.child(
                        div()
                            .text_size(px(font_size::BUTTON))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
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
                    row.child(render_mention_attach_buttons(
                        "attach-mention",
                        tab_id,
                        mention,
                        Some(&side_chat_targets),
                        tokens,
                        cx,
                    ))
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
                            .text_size(px(font_size::TRIGGER))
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
                                    files.toggle_wrap(&app.state.settings.parsed_config.files);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .pl_1()
                            .font_family(app.state.appearance.mono_font_family())
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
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

    let widest_row = (!wrap_lines).then(|| (0..rows.len()).max_by_key(|idx| rows[*idx].text.len()));
    let syntax_lang = SyntaxLang::from_path(open_path.as_deref());
    let theme_mode = app.state.theme_mode;

    let viewer_body = if open_path.is_some() {
        uniform_list(
            ("file-content-list", tab_id),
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
                                .map(|el| {
                                    if wrap_lines {
                                        el.flex_1().min_w_0().overflow_hidden()
                                    } else {
                                        el.flex_shrink_0()
                                    }
                                })
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                .whitespace_nowrap()
                                .child(text)
                                .into_any_element()
                        } else {
                            div()
                                .map(|el| {
                                    if wrap_lines {
                                        el.flex_1().min_w_0().overflow_hidden()
                                    } else {
                                        el.flex_shrink_0()
                                    }
                                })
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                .whitespace_nowrap()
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
                            .when(line_numbers, |el| {
                                el.child(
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
                            })
                            .child(code_el)
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .track_scroll(file_scroll)
        .when_some(widest_row, |list, widest| {
            list.with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .with_width_from_item(widest)
        })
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
                    .child(app.state.shown(&sanitize_single_line(&report))),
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

    let mono_px = app.state.terminal_mono_px();
    let row_height_px = app.state.terminal_row_height_px();
    let cursor_style = app.state.settings.parsed_config.terminal.cursor_style;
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
                cursor_style,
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
    cursor_style: zeal_core::TerminalCursorStyle,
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
        let is_cursor = cursor_col == Some(col_idx);
        let non_block_cursor = is_cursor && cursor_style != zeal_core::TerminalCursorStyle::Block;
        if is_cursor && cursor_style == zeal_core::TerminalCursorStyle::Block {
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

        if non_block_cursor {
            if let Some(prev) = current_style.take()
                && !current_text.is_empty()
            {
                row = flush(row, prev, std::mem::take(&mut current_text));
            }
            let mut span = div()
                .relative()
                .text_size(px(mono_px))
                .text_color(ThemeTokens::color(style.fg))
                .whitespace_nowrap()
                .child(glyph);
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
            let indicator = match cursor_style {
                zeal_core::TerminalCursorStyle::Bar => div()
                    .absolute()
                    .left_0()
                    .top(px(1.0))
                    .bottom(px(1.0))
                    .w(px(2.0))
                    .bg(ThemeTokens::color(tokens.accent)),
                zeal_core::TerminalCursorStyle::Underline => div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(2.0))
                    .bg(ThemeTokens::color(tokens.accent)),
                zeal_core::TerminalCursorStyle::Block => unreachable!(),
            };
            row = row.child(span.child(indicator));
            continue;
        }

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

    #[test]
    fn right_pane_tab_states_are_distinct_and_readable_across_themes() {
        use crate::theme::{SurfaceStyle, ThemeMode, contrast_ratio};

        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let t = ThemeTokens::for_mode(mode, SurfaceStyle::Solid);
            // Active, partner, and resting inactive tabs must use distinct flat fills.
            assert_ne!(t.surface_active_item, t.surface_subtle);
            assert_ne!(t.surface_active_item, t.surface_canvas);
            assert_ne!(t.surface_subtle, t.surface_canvas);
            // Active close-button hover fill must differ from the active tab fill.
            assert_ne!(t.surface_button_secondary_hover, t.surface_active_item);
            // Primary and secondary labels meet WCAG 4.5:1 on active and partner fills.
            for bg in [t.surface_active_item, t.surface_subtle] {
                let primary = contrast_ratio(t.text_primary, bg, t.surface_canvas);
                let secondary = contrast_ratio(t.text_secondary, bg, t.surface_canvas);
                assert!(
                    primary >= 4.5,
                    "tab text_primary contrast {primary:.2} on {bg:08X} in {mode:?}"
                );
                assert!(
                    secondary >= 4.5,
                    "tab text_secondary contrast {secondary:.2} on {bg:08X} in {mode:?}"
                );
            }
        }
    }
}
