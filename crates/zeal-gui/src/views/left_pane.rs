//! Collapsible Left Pane: Workspaces & Threads (virtualized), Background Tasks,
//! Delegated Subagents, and live Provider/ACP health badges.

use crate::actions::{InputFocus, PendingConfirmation, sanitize_single_line};
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::right_pane::{
    DEFAULT_SIDEBAR_TASK_ROWS, LeftPaneState, PROJECT_MENU_WIDTH_PX, archived_list_height,
    format_relative_time, hit_test_project_header, is_running, project_menu_position,
    session_activity_ts,
};
use crate::shortcuts::ShortcutAction;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use crate::zeal_mark::ZealMark;
use gpui::{
    Animation, AnimationExt, BoxShadow, ClickEvent, Context, FontWeight, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement, SharedString, Styled, canvas, div, point,
    prelude::*, px, rgba,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeal_protocol::{SessionActivity, SessionSummary, SubagentStatus, TaskStatus};

const SIDEBAR_MARK_SIZE_PX: f32 = 15.0;
const SIDEBAR_WORKING_DELAY: Duration = Duration::from_millis(180);

/// Trailing status presentation for a sidebar chat row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarRowIndicator {
    Timestamp,
    Working { started_at: Instant },
    Completed,
    Attention(&'static str),
}

fn sidebar_row_indicator(
    activity: SessionActivity,
    working_started_at: Option<Instant>,
    now: Instant,
) -> SidebarRowIndicator {
    match activity {
        SessionActivity::Idle => SidebarRowIndicator::Timestamp,
        SessionActivity::Working => match working_started_at {
            Some(started_at)
                if now.saturating_duration_since(started_at) >= SIDEBAR_WORKING_DELAY =>
            {
                SidebarRowIndicator::Working { started_at }
            }
            _ => SidebarRowIndicator::Timestamp,
        },
        SessionActivity::Completed => SidebarRowIndicator::Completed,
        SessionActivity::WaitingApproval => SidebarRowIndicator::Attention("Waiting for approval"),
        SessionActivity::Paused => SidebarRowIndicator::Attention("Paused"),
        SessionActivity::Interrupted => SidebarRowIndicator::Attention("Interrupted"),
        SessionActivity::Failed => SidebarRowIndicator::Attention("Failed"),
    }
}

fn keyed_element_id(prefix: &str, key: &str) -> SharedString {
    SharedString::from(format!("{prefix}-{key}"))
}

pub(crate) fn render_left_pane(
    app: &ZealGuiApp,
    width: f32,
    window_height: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let desktop = &state.settings.parsed_config.desktop;
    let recent_grouping = desktop.sidebar_grouping == zeal_core::SidebarGrouping::RecentActivity;
    let hide_completed = desktop.hide_completed_chats;
    let include_session = |s: &SessionSummary| state.session_visible_when_hiding_completed(s);

    let pinned = state.left_pane.pinned_sessions(&state.sessions);
    let unassigned: Vec<&SessionSummary> = if recent_grouping {
        Vec::new()
    } else {
        state
            .left_pane
            .unassigned_sessions(&state.sessions)
            .into_iter()
            .filter(|s| include_session(s))
            .collect()
    };
    let grouped = if recent_grouping {
        Vec::new()
    } else {
        state
            .left_pane
            .unpinned_sessions_by_workspace_filtered(&state.sessions, include_session)
    };
    let recent_flat = if recent_grouping {
        state
            .left_pane
            .unpinned_sessions_by_recent_activity(&state.sessions, include_session)
    } else {
        Vec::new()
    };
    let hidden_completed_count = if hide_completed {
        state
            .sessions
            .iter()
            .filter(|s| !s.archived && !include_session(s))
            .count()
    } else {
        0
    };
    let archived = state
        .left_pane
        .archived_sessions_oldest_first(&state.sessions);

    let open_menu_sid = state.left_pane.thread_menu_session_id.clone();
    let open_proj_ws = state.left_pane.project_menu_workspace.clone();
    let renaming_sid = state.left_pane.renaming_session_id.clone();
    let rename_draft = state.left_pane.rename_draft.clone();
    let renaming_proj_ws = state.left_pane.renaming_project_workspace.clone();
    let proj_rename_draft = state.left_pane.project_rename_draft.clone();
    let caret_visible = app.caret_visible;
    let row_h = if state.appearance.density.is_compact() {
        22.0
    } else {
        26.0
    };
    let proj_hdr_h = if state.appearance.density.is_compact() {
        27.0
    } else {
        32.0
    };

    let active_drag = app.project_drag.as_ref().filter(|d| d.active);
    let project_order_snapshot: Vec<String> = grouped.iter().map(|(ws, _)| ws.clone()).collect();
    app.project_header_bounds.borrow_mut().clear();
    *app.left_threads_scroll_bounds.borrow_mut() = None;

    let has_any_rows = !pinned.is_empty()
        || !unassigned.is_empty()
        || !grouped.is_empty()
        || !recent_flat.is_empty()
        || !archived.is_empty()
        || hidden_completed_count > 0;
    let mut row_uid = 0usize;

    let render_session_row = |s: &SessionSummary,
                              uid: usize,
                              nested: bool,
                              cx: &mut Context<ZealGuiApp>|
     -> gpui::AnyElement {
        let session_id = &s.session_id;
        let title = sanitize_single_line(&s.title);
        let relative_time = format_relative_time(session_activity_ts(s), now_unix);
        let active = state.active_session_id.as_deref() == Some(session_id.as_str());
        let is_renaming = renaming_sid.as_deref() == Some(session_id.as_str());
        if is_renaming {
            let draft_display = if rename_draft.is_empty() {
                "Enter title…".to_string()
            } else {
                sanitize_single_line(&rename_draft)
            };
            return div()
                .id(("thread-rename-row", uid))
                .w_full()
                .h(px(row_h))
                .px_1()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px_2()
                        .py_0p5()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_focus))
                        .bg(ThemeTokens::color(tokens.surface_canvas))
                        .flex()
                        .items_center()
                        .text_xs()
                        .text_color(ThemeTokens::color(if rename_draft.is_empty() {
                            tokens.text_muted
                        } else {
                            tokens.text_primary
                        }))
                        .when(rename_draft.is_empty(), |row| {
                            row.child(caret_bar(caret_visible, 13.0, tokens))
                                .child(draft_display.clone())
                        })
                        .when(!rename_draft.is_empty(), |row| {
                            row.child(div().min_w_0().truncate().child(draft_display))
                                .child(caret_bar(caret_visible, 13.0, tokens))
                        }),
                )
                .into_any_element();
        }

        let sid = session_id.clone();
        let menu_sid = session_id.clone();
        let menu_sid_key = session_id.clone();
        let right_click_sid = session_id.clone();
        let menu_open = open_menu_sid.as_deref() == Some(session_id.as_str());
        let grp = format!("thread-row-grp-{uid}");
        let row_activity = state.session_activity(session_id);
        let row_indicator = sidebar_row_indicator(
            row_activity,
            state.working_session_started_at(session_id),
            Instant::now(),
        );
        let reduced_motion = state.appearance.reduced_motion;
        let status_slot = match row_indicator {
            SidebarRowIndicator::Timestamp => div()
                .flex_shrink_0()
                .min_w(px(SIDEBAR_MARK_SIZE_PX))
                .h(px(SIDEBAR_MARK_SIZE_PX))
                .flex()
                .items_center()
                .justify_end()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(relative_time)
                .into_any_element(),
            SidebarRowIndicator::Working { started_at } => div()
                .id(("thread-status", uid))
                .flex_shrink_0()
                .w(px(SIDEBAR_MARK_SIZE_PX))
                .h(px(SIDEBAR_MARK_SIZE_PX))
                .flex()
                .items_center()
                .justify_center()
                .tooltip(text_tooltip("Working", tokens))
                .child(
                    ZealMark::breathe(started_at)
                        .size_px(SIDEBAR_MARK_SIZE_PX)
                        .color(tokens.text_primary)
                        .reduced_motion(reduced_motion),
                )
                .into_any_element(),
            SidebarRowIndicator::Completed => div()
                .id(("thread-status", uid))
                .flex_shrink_0()
                .w(px(SIDEBAR_MARK_SIZE_PX))
                .h(px(SIDEBAR_MARK_SIZE_PX))
                .flex()
                .items_center()
                .justify_center()
                .tooltip(text_tooltip("Completed", tokens))
                .child(
                    ZealMark::rest(SIDEBAR_MARK_SIZE_PX)
                        .color(tokens.success)
                        .reduced_motion(true),
                )
                .into_any_element(),
            SidebarRowIndicator::Attention(label) => div()
                .id(("thread-status", uid))
                .flex_shrink_0()
                .w(px(SIDEBAR_MARK_SIZE_PX))
                .h(px(SIDEBAR_MARK_SIZE_PX))
                .flex()
                .items_center()
                .justify_center()
                .tooltip(text_tooltip(label, tokens))
                .child(
                    ZealMark::rest(SIDEBAR_MARK_SIZE_PX)
                        .color(tokens.warning)
                        .reduced_motion(true),
                )
                .into_any_element(),
        };
        div()
            .id(("thread-row", uid))
            .group(grp.clone())
            .cursor_pointer()
            .w_full()
            .h(px(row_h))
            .flex_shrink_0()
            .px(px(if nested { 8.0 } else { 10.0 }))
            .rounded(px(radius::ROW))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .when(active, |row| {
                row.bg(ThemeTokens::color(tokens.surface_active_item))
            })
            .when(!active, |row| {
                row.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    app.state.left_pane.close_project_menu();
                    app.state.left_pane.thread_menu_session_id = Some(right_click_sid.clone());
                    app.state.left_pane.thread_menu_anchor = Some((
                        f32::from(ev.position.x).round() as i32,
                        f32::from(ev.position.y).round() as i32,
                    ));
                    app.state.left_pane.thread_menu_assign_open = false;
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.state.left_pane.close_thread_menu();
                app.switch_to_session(sid.clone(), cx);
            }))
            .child(
                div()
                    .id(("thread-title", uid))
                    .flex_1()
                    .min_w_0()
                    .text_size(px(if nested {
                        font_size::TRIGGER
                    } else {
                        font_size::BASE
                    }))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(ThemeTokens::color(if active {
                        tokens.text_primary
                    } else {
                        tokens.text_secondary
                    }))
                    .when(!title.is_empty(), |el| {
                        el.tooltip(text_tooltip(title.clone(), tokens))
                    })
                    .overflow_hidden()
                    .pr_0p5()
                    .truncate()
                    .child(title),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(status_slot)
                    .child(
                        div()
                            .id(("thread-menu-btn", uid))
                            .tab_index(0)
                            .cursor_pointer()
                            .p_0p5()
                            .rounded(px(radius::KEYCAP))
                            .tooltip(text_tooltip("Chat options", tokens))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if menu_open { 1.0 } else { 0.0 })
                            .group_hover(grp, |s| s.opacity(1.0))
                            .focus(|s| {
                                s.opacity(1.0)
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .border_1()
                                    .border_color(ThemeTokens::color(tokens.border_focus))
                            })
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .child(lucide_icon(Icon::Ellipsis, 13.0, tokens.text_secondary))
                            .on_key_down(cx.listener(move |app, ev: &KeyDownEvent, _w, cx| {
                                if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                                    cx.stop_propagation();
                                    app.state.left_pane.close_project_menu();
                                    if app.state.left_pane.thread_menu_session_id.as_deref()
                                        == Some(menu_sid_key.as_str())
                                    {
                                        app.state.left_pane.close_thread_menu();
                                    } else {
                                        app.state.left_pane.thread_menu_session_id =
                                            Some(menu_sid_key.clone());
                                    }
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |app, ev: &ClickEvent, _w, cx| {
                                cx.stop_propagation();
                                app.state.left_pane.close_project_menu();
                                if app.state.left_pane.thread_menu_session_id.as_deref()
                                    == Some(menu_sid.as_str())
                                {
                                    app.state.left_pane.close_thread_menu();
                                } else {
                                    let pos = ev.position();
                                    app.state.left_pane.thread_menu_session_id =
                                        Some(menu_sid.clone());
                                    app.state.left_pane.thread_menu_anchor = Some((
                                        f32::from(pos.x).round() as i32,
                                        f32::from(pos.y).round() as i32,
                                    ));
                                }
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    };

    let threads_section = if !has_any_rows {
        div()
            .flex_1()
            .min_h_0()
            .px_2()
            .py_2()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child(if state.sessions.is_empty() {
                "No chats yet"
            } else {
                "No matching chats"
            })
            .into_any_element()
    } else {
        let mut scroll = div()
            .id("left-threads-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_0p5();

        if !pinned.is_empty() {
            scroll = scroll.child(
                div()
                    .id("pinned-hdr")
                    .w_full()
                    .h(px(row_h))
                    .px_2p5()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(font_size::SECTION_HEADER))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(lucide_icon(Icon::Pin, 11.0, tokens.icon_muted()))
                    .child("Pinned"),
            );
            for s in pinned {
                let uid = row_uid;
                row_uid += 1;
                scroll = scroll.child(render_session_row(s, uid, false, cx));
            }
        }

        if !unassigned.is_empty() {
            for s in unassigned {
                let uid = row_uid;
                row_uid += 1;
                scroll = scroll.child(render_session_row(s, uid, false, cx));
            }
        }

        if !recent_flat.is_empty() {
            scroll = scroll.child(
                div()
                    .id("recent-activity-hdr")
                    .w_full()
                    .h(px(row_h))
                    .px_2p5()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(font_size::SECTION_HEADER))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child("Recent activity"),
            );
            for s in recent_flat {
                let uid = row_uid;
                row_uid += 1;
                scroll = scroll.child(render_session_row(s, uid, false, cx));
            }
        }

        if hidden_completed_count > 0 {
            let hidden_label = if hidden_completed_count == 1 {
                "1 completed chat hidden".to_string()
            } else {
                format!("{hidden_completed_count} completed chats hidden")
            };
            scroll = scroll.child(
                div()
                    .id("left-hidden-completed-row")
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(div().min_w_0().truncate().child(hidden_label))
                    .child(
                        div()
                            .id("left-show-completed-btn")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .text_color(ThemeTokens::color(tokens.accent))
                            .hover(|s| s.underline())
                            .child("Show")
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.set_config_value(
                                    "desktop",
                                    "hide_completed_chats",
                                    "false",
                                    cx,
                                );
                            })),
                    ),
            );
        }

        for (proj_idx, (ws_root, sessions)) in grouped.into_iter().enumerate() {
            let norm_key = ws_root.replace('\\', "/").to_lowercase();
            let display_name =
                state.shown_project(&ws_root, &state.left_pane.project_display_name(&ws_root));
            let is_pinned = state.left_pane.is_project_pinned(&ws_root);
            let is_collapsed = state.left_pane.is_project_collapsed(&ws_root);
            let expand_progress = app
                .project_expand_values
                .get(&norm_key)
                .copied()
                .unwrap_or(if is_collapsed { 0.0 } else { 1.0 })
                .clamp(0.0, 1.0);
            let is_being_dragged = active_drag
                .is_some_and(|d| d.workspace_root.replace('\\', "/").to_lowercase() == norm_key);
            let show_drop_before = active_drag.is_some_and(|d| d.target_index == proj_idx);

            if show_drop_before {
                scroll = scroll.child(
                    div()
                        .w_full()
                        .h(px(2.0))
                        .my(px(2.0))
                        .rounded_full()
                        .bg(ThemeTokens::color(tokens.accent)),
                );
            }

            let is_renaming = renaming_proj_ws.as_deref() == Some(ws_root.as_str());
            let header_el = if is_renaming {
                let draft_display = if proj_rename_draft.is_empty() {
                    "Project name…".to_string()
                } else {
                    sanitize_single_line(&proj_rename_draft)
                };
                div()
                    .id(("ws-rename-row", proj_idx))
                    .w_full()
                    .h(px(row_h))
                    .px_1()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_0p5()
                            .rounded(px(radius::CONTROL))
                            .border_1()
                            .border_color(ThemeTokens::color(tokens.border_focus))
                            .bg(ThemeTokens::color(tokens.surface_canvas))
                            .flex()
                            .items_center()
                            .text_xs()
                            .text_color(ThemeTokens::color(if proj_rename_draft.is_empty() {
                                tokens.text_muted
                            } else {
                                tokens.text_primary
                            }))
                            .when(proj_rename_draft.is_empty(), |row| {
                                row.child(caret_bar(caret_visible, 13.0, tokens))
                                    .child(draft_display.clone())
                            })
                            .when(!proj_rename_draft.is_empty(), |row| {
                                row.child(div().min_w_0().truncate().child(draft_display))
                                    .child(caret_bar(caret_visible, 13.0, tokens))
                            }),
                    )
                    .into_any_element()
            } else {
                let grp = format!("ws-hdr-grp-{proj_idx}");
                let ws_for_plus = ws_root.clone();
                let ws_for_menu = ws_root.clone();
                let ws_for_rclick = ws_root.clone();
                let ws_for_drag = ws_root.clone();
                let name_for_drag = display_name.clone();
                let order_for_drag = project_order_snapshot.clone();
                let ws_for_bounds = ws_root.clone();
                let bounds_slot = app.project_header_bounds.clone();
                let menu_open = open_proj_ws.as_deref() == Some(ws_root.as_str());

                div()
                    .id(("ws-hdr", proj_idx))
                    .group(grp.clone())
                    .relative()
                    .cursor_pointer()
                    .w_full()
                    .h(px(proj_hdr_h))
                    .flex_shrink_0()
                    .when(proj_idx > 0, |el| el.mt_1())
                    .px_2()
                    .rounded(px(radius::ROW))
                    .opacity(if is_being_dragged { 0.35 } else { 1.0 })
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, ev: &MouseDownEvent, _w, cx| {
                            app.start_project_pointer_down(
                                ws_for_drag.clone(),
                                name_for_drag.clone(),
                                ev.position.y,
                                order_for_drag.clone(),
                                cx,
                            );
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, ev: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                            app.state.left_pane.open_project_menu(
                                ws_for_rclick.clone(),
                                (
                                    f32::from(ev.position.x).round() as i32,
                                    f32::from(ev.position.y).round() as i32,
                                ),
                            );
                            cx.notify();
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _w, _cx| {
                                bounds_slot.borrow_mut().push((
                                    ws_for_bounds.clone(),
                                    f32::from(bounds.origin.x),
                                    f32::from(bounds.origin.y),
                                    f32::from(bounds.size.width),
                                    f32::from(bounds.size.height),
                                ));
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(lucide_icon(
                                if is_collapsed {
                                    Icon::ChevronRight
                                } else {
                                    Icon::ChevronDown
                                },
                                12.0,
                                tokens.icon_muted(),
                            ))
                            .child(lucide_icon(
                                if is_collapsed {
                                    Icon::Folder
                                } else {
                                    Icon::FolderOpen
                                },
                                14.0,
                                tokens.text_secondary,
                            ))
                            .when(is_pinned, |row| {
                                row.child(lucide_icon(Icon::Pin, 11.0, tokens.accent_text))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(font_size::BASE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .truncate()
                                    .child(display_name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_0p5()
                            .opacity(if menu_open { 1.0 } else { 0.0 })
                            .group_hover(grp, |s| s.opacity(1.0))
                            .child(
                                div()
                                    .id(("ws-new-chat-btn", proj_idx))
                                    .cursor_pointer()
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(radius::KEYCAP))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .tooltip(text_tooltip("New chat in project", tokens))
                                    .child(lucide_icon(Icon::Plus, 12.5, tokens.text_secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        app.create_new_session_in_workspace(
                                            ws_for_plus.clone(),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .id(("ws-menu-btn", proj_idx))
                                    .cursor_pointer()
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(radius::KEYCAP))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .tooltip(text_tooltip("Project options", tokens))
                                    .child(lucide_icon(Icon::Ellipsis, 12.5, tokens.text_secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .on_click(cx.listener(move |app, ev: &ClickEvent, _w, cx| {
                                        cx.stop_propagation();
                                        if app.state.left_pane.project_menu_workspace.as_deref()
                                            == Some(ws_for_menu.as_str())
                                        {
                                            app.state.left_pane.close_project_menu();
                                        } else {
                                            let pos = ev.position();
                                            app.state.left_pane.open_project_menu(
                                                ws_for_menu.clone(),
                                                (
                                                    f32::from(pos.x).round() as i32,
                                                    f32::from(pos.y).round() as i32,
                                                ),
                                            );
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element()
            };

            scroll = scroll.child(header_el);

            // Smoothly animated expand/retract container for this project's nested chats
            if expand_progress > 0.005 {
                let full_h = (sessions.len() as f32) * (row_h + 2.0) + 2.0;
                let sessions_col = div()
                    .w_full()
                    .h(px((full_h * expand_progress).round()))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .opacity(expand_progress)
                    .pl(px(14.0))
                    .child(
                        div()
                            .w_full()
                            .pl(px(8.0))
                            .border_l_1()
                            .border_color(ThemeTokens::color(tokens.border_hairline))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(sessions.into_iter().map(|s| {
                                let uid = row_uid;
                                row_uid += 1;
                                render_session_row(s, uid, true, cx)
                            })),
                    );
                scroll = scroll.child(sessions_col);
            }
        }

        scroll.into_any_element()
    };

    let tasks_section = if !state.left_pane.has_tasks_or_subagents() {
        None
    } else {
        let counts = state.left_pane.task_status_counts();
        let collapsed = state.left_pane.tasks_section_collapsed;
        let ordered_tasks = state.left_pane.ordered_tasks();
        let ordered_subagents = state.left_pane.ordered_subagents();
        let total_tasks = ordered_tasks.len();
        let total_subagents = ordered_subagents.len();
        let total_work = total_tasks + total_subagents;
        let task_limit = state.left_pane.visible_task_limit();
        let subagent_limit = state.left_pane.visible_subagent_limit();

        let section_label = match (total_tasks > 0, total_subagents > 0) {
            (true, true) => "Tasks & Subagents",
            (true, false) => "Tasks",
            (false, true) => "Subagents",
            (false, false) => "Tasks",
        };
        let header_tooltip = format!(
            "{section_label} · {} needing attention, {} running, {total_work} total — click to {}",
            counts.attention,
            counts.running,
            if collapsed { "expand" } else { "collapse" }
        );
        let summary_el = if counts.attention > 0 {
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1()
                .text_size(px(font_size::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.warning))
                .child(lucide_icon(
                    Icon::TriangleExclamationPoint,
                    11.0,
                    tokens.warning,
                ))
                .child(format!("{} attention", counts.attention))
                .into_any_element()
        } else if counts.running > 0 {
            div()
                .flex_shrink_0()
                .text_size(px(font_size::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.accent_text))
                .child(format!("{} running", counts.running))
                .into_any_element()
        } else {
            div()
                .flex_shrink_0()
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(total_work.to_string())
                .into_any_element()
        };

        let header = div()
            .id("left-tasks-header")
            .tab_index(0)
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .h(px(row_h))
            .px_2p5()
            .rounded(px(radius::ROW))
            .border_1()
            .border_color(ThemeTokens::color(0x0000_0000))
            .focus(|s| {
                s.border_color(ThemeTokens::color(tokens.border_focus))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
            })
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5()
            .tooltip(text_tooltip(header_tooltip, tokens))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(lucide_icon(
                        if collapsed {
                            Icon::ChevronRight
                        } else {
                            Icon::ChevronDown
                        },
                        12.0,
                        tokens.icon_muted(),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(font_size::SECTION_HEADER))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .truncate()
                            .child(section_label),
                    ),
            )
            .child(summary_el)
            .on_key_down(cx.listener(|app, ev: &KeyDownEvent, _w, cx| {
                if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                    cx.stop_propagation();
                    app.state.left_pane.tasks_section_collapsed =
                        !app.state.left_pane.tasks_section_collapsed;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.left_pane.tasks_section_collapsed =
                    !app.state.left_pane.tasks_section_collapsed;
                cx.notify();
            }));

        let mut section = div()
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .px_2()
            .pt_1p5()
            .pb_0p5()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(header);

        if !collapsed {
            let mut tasks_list = div()
                .id("left-tasks-scroll")
                .max_h(px(220.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_0p5();

            for task in ordered_tasks.into_iter().take(task_limit) {
                let status_color = match task.status {
                    TaskStatus::Running => tokens.accent_text,
                    TaskStatus::Parked => tokens.warning,
                    TaskStatus::Done => tokens.success,
                    TaskStatus::Failed => tokens.danger,
                    TaskStatus::Queued | TaskStatus::Cancelled => tokens.text_secondary,
                };
                let status_icon = match task.status {
                    TaskStatus::Parked => Icon::ShieldExclamationPoint,
                    TaskStatus::Failed => Icon::TriangleExclamationPoint,
                    TaskStatus::Done => Icon::Check,
                    TaskStatus::Cancelled => Icon::X,
                    TaskStatus::Running | TaskStatus::Queued => Icon::Activity,
                };
                let backend_label = task
                    .backend
                    .map(|b| {
                        crate::activity_model::backend_display_label(b, task.acp_agent.as_deref())
                    })
                    .unwrap_or_else(|| "auto".to_string());
                let task_id = task.id.clone();
                let attach_sid = task.session_id.clone();
                let can_cancel = matches!(
                    task.status,
                    TaskStatus::Queued | TaskStatus::Running | TaskStatus::Parked
                );
                let prompt = sanitize_single_line(task.prompt.lines().next().unwrap_or(""));
                let error_preview = (task.status == TaskStatus::Failed)
                    .then_some(task.error.as_deref())
                    .flatten()
                    .map(sanitize_single_line)
                    .filter(|s| !s.is_empty());

                tasks_list = tasks_list.child(
                    div()
                        .id(keyed_element_id("left-task", &task.id))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(radius::ROW))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .min_w_0()
                                        .child(lucide_icon(status_icon, 11.5, status_color))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(status_color))
                                                .truncate()
                                                .child(format!(
                                                    "{} · {backend_label}",
                                                    crate::activity_model::task_status_label(
                                                        task.status
                                                    )
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .when_some(attach_sid, |row, sid| {
                                            let key_sid = sid.clone();
                                            row.child(
                                                div()
                                                    .id(keyed_element_id("task-attach", &task.id))
                                                    .tab_index(0)
                                                    .cursor_pointer()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(radius::KEYCAP))
                                                    .border_1()
                                                    .border_color(ThemeTokens::color(0x0000_0000))
                                                    .focus(|s| {
                                                        s.border_color(ThemeTokens::color(
                                                            tokens.border_focus,
                                                        ))
                                                        .bg(ThemeTokens::color(
                                                            tokens.surface_active_item,
                                                        ))
                                                    })
                                                    .hover(|s| {
                                                        s.bg(ThemeTokens::color(
                                                            tokens.surface_active_item,
                                                        ))
                                                    })
                                                    .tooltip(text_tooltip(
                                                        "Open task session",
                                                        tokens,
                                                    ))
                                                    .text_xs()
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child("Open")
                                                    .on_key_down(cx.listener(
                                                        move |app, ev: &KeyDownEvent, _w, cx| {
                                                            if ev.keystroke.key == "enter"
                                                                || ev.keystroke.key == "space"
                                                            {
                                                                cx.stop_propagation();
                                                                app.switch_to_session(
                                                                    key_sid.clone(),
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |app, _ev, _w, cx| {
                                                            app.switch_to_session(sid.clone(), cx);
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(can_cancel, |row| {
                                            let key_task_id = task_id.clone();
                                            row.child(
                                                div()
                                                    .id(keyed_element_id("task-cancel", &task.id))
                                                    .tab_index(0)
                                                    .cursor_pointer()
                                                    .p_0p5()
                                                    .rounded(px(radius::KEYCAP))
                                                    .border_1()
                                                    .border_color(ThemeTokens::color(0x0000_0000))
                                                    .focus(|s| {
                                                        s.border_color(ThemeTokens::color(
                                                            tokens.border_focus,
                                                        ))
                                                        .bg(ThemeTokens::color(
                                                            tokens.surface_active_item,
                                                        ))
                                                    })
                                                    .hover(|s| {
                                                        s.bg(ThemeTokens::color(
                                                            tokens.surface_active_item,
                                                        ))
                                                    })
                                                    .tooltip(text_tooltip(
                                                        "Cancel background task",
                                                        tokens,
                                                    ))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(lucide_icon(
                                                        Icon::X,
                                                        12.0,
                                                        tokens.danger,
                                                    ))
                                                    .on_key_down(cx.listener(
                                                        move |app, ev: &KeyDownEvent, _w, cx| {
                                                            if ev.keystroke.key == "enter"
                                                                || ev.keystroke.key == "space"
                                                            {
                                                                cx.stop_propagation();
                                                                app.send(
                                                                    LeftPaneState::build_cancel_task_command(
                                                                        &key_task_id,
                                                                    ),
                                                                );
                                                                cx.notify();
                                                            }
                                                        },
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |app, _ev, _w, cx| {
                                                            app.send(
                                                                LeftPaneState::build_cancel_task_command(
                                                                    &task_id,
                                                                ),
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id(keyed_element_id("task-prompt", &task.id))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .truncate()
                                .when(!prompt.is_empty(), |el| {
                                    el.tooltip(text_tooltip(prompt.clone(), tokens))
                                })
                                .child(prompt),
                        )
                        .when_some(error_preview, |el, err| {
                            let err = app.state.shown(&err);
                            el.child(
                                div()
                                    .id(keyed_element_id("task-error", &task.id))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .truncate()
                                    .tooltip(text_tooltip(err.clone(), tokens))
                                    .child(err),
                            )
                        }),
                );
            }

            if total_tasks > task_limit {
                let remaining = total_tasks - task_limit;
                let label = if remaining == 1 {
                    "Show 1 more task".to_string()
                } else {
                    format!("Show {remaining} more tasks")
                };
                tasks_list = tasks_list.child(
                    div()
                        .id("left-tasks-show-more")
                        .tab_index(0)
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::ROW))
                        .border_1()
                        .border_color(ThemeTokens::color(0x0000_0000))
                        .focus(|s| {
                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(label)
                        .on_key_down(cx.listener(|app, ev: &KeyDownEvent, _w, cx| {
                            if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                                cx.stop_propagation();
                                app.state.left_pane.reveal_more_tasks();
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.left_pane.reveal_more_tasks();
                            cx.notify();
                        })),
                );
            } else if task_limit > DEFAULT_SIDEBAR_TASK_ROWS
                && total_tasks > DEFAULT_SIDEBAR_TASK_ROWS
            {
                tasks_list = tasks_list.child(
                    div()
                        .id("left-tasks-show-less")
                        .tab_index(0)
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::ROW))
                        .border_1()
                        .border_color(ThemeTokens::color(0x0000_0000))
                        .focus(|s| {
                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Show fewer tasks")
                        .on_key_down(cx.listener(|app, ev: &KeyDownEvent, _w, cx| {
                            if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                                cx.stop_propagation();
                                app.state.left_pane.reset_task_limit();
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.left_pane.reset_task_limit();
                            cx.notify();
                        })),
                );
            }

            if total_tasks > 0 && total_subagents > 0 {
                tasks_list = tasks_list.child(
                    div()
                        .px_2p5()
                        .pt_1()
                        .pb_0p5()
                        .text_size(px(font_size::SECTION_HEADER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(format!("Subagents ({total_subagents})")),
                );
            }

            for agent in ordered_subagents.into_iter().take(subagent_limit) {
                let open_sid = agent.session_id.clone();
                let open_aid = agent.agent_id.clone();
                let stop_sid = agent.session_id.clone();
                let stop_aid = agent.agent_id.clone();
                let agent_status_color = match agent.status {
                    SubagentStatus::Running => tokens.accent_text,
                    SubagentStatus::Completed => tokens.success,
                    SubagentStatus::Failed => tokens.danger,
                    SubagentStatus::Cancelled => tokens.text_secondary,
                };
                let agent_status_icon = match agent.status {
                    SubagentStatus::Running => Icon::Activity,
                    SubagentStatus::Completed => Icon::Check,
                    SubagentStatus::Failed => Icon::TriangleExclamationPoint,
                    SubagentStatus::Cancelled => Icon::X,
                };
                let backend_label = crate::activity_model::backend_display_label(
                    agent.backend,
                    agent.acp_agent.as_deref(),
                );
                let full_prompt = if !agent.prompt.trim().is_empty() {
                    sanitize_single_line(agent.prompt.lines().next().unwrap_or(""))
                } else {
                    sanitize_single_line(&agent.agent_id)
                };
                let task_label = if !agent.prompt.trim().is_empty() {
                    crate::activity_model::first_line_preview(&agent.prompt, 44)
                } else {
                    sanitize_single_line(&agent.agent_id)
                };

                tasks_list = tasks_list.child(
                    div()
                        .id(keyed_element_id("left-subagent", &agent.agent_id))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(radius::ROW))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .min_w_0()
                                        .child(lucide_icon(
                                            agent_status_icon,
                                            11.5,
                                            agent_status_color,
                                        ))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(agent_status_color))
                                                .truncate()
                                                .child(format!(
                                                    "{} · {backend_label}",
                                                    crate::activity_model::subagent_status_label(
                                                        agent.status
                                                    )
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .child({
                                            let key_open_sid = open_sid.clone();
                                            let key_open_aid = open_aid.clone();
                                            div()
                                                .id(keyed_element_id(
                                                    "subagent-open",
                                                    &agent.agent_id,
                                                ))
                                                .tab_index(0)
                                                .cursor_pointer()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(px(radius::KEYCAP))
                                                .border_1()
                                                .border_color(ThemeTokens::color(0x0000_0000))
                                                .focus(|s| {
                                                    s.border_color(ThemeTokens::color(
                                                        tokens.border_focus,
                                                    ))
                                                    .bg(ThemeTokens::color(
                                                        tokens.surface_active_item,
                                                    ))
                                                })
                                                .hover(|s| {
                                                    s.bg(ThemeTokens::color(
                                                        tokens.surface_active_item,
                                                    ))
                                                })
                                                .tooltip(text_tooltip(
                                                    "Open subagent details",
                                                    tokens,
                                                ))
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child("Open")
                                                .on_key_down(cx.listener(
                                                    move |app, ev: &KeyDownEvent, _w, cx| {
                                                        if ev.keystroke.key == "enter"
                                                            || ev.keystroke.key == "space"
                                                        {
                                                            cx.stop_propagation();
                                                            if app
                                                                .state
                                                                .active_session_id
                                                                .as_deref()
                                                                == Some(key_open_sid.as_str())
                                                            {
                                                                app.state.open_agent_detail(
                                                                    &key_open_aid,
                                                                );
                                                                cx.notify();
                                                            } else {
                                                                app.switch_to_session(
                                                                    key_open_sid.clone(),
                                                                    cx,
                                                                );
                                                                app.state.focused_agent_id =
                                                                    Some(key_open_aid.clone());
                                                            }
                                                        }
                                                    },
                                                ))
                                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                    if app.state.active_session_id.as_deref()
                                                        == Some(open_sid.as_str())
                                                    {
                                                        app.state.open_agent_detail(&open_aid);
                                                        cx.notify();
                                                    } else {
                                                        app.switch_to_session(open_sid.clone(), cx);
                                                        app.state.focused_agent_id =
                                                            Some(open_aid.clone());
                                                    }
                                                }))
                                        })
                                        .when(is_running(agent), |row| {
                                            let key_stop_sid = stop_sid.clone();
                                            let key_stop_aid = stop_aid.clone();
                                            row.child(
                                                div()
                                                    .id(keyed_element_id(
                                                        "subagent-stop",
                                                        &agent.agent_id,
                                                    ))
                                                    .tab_index(0)
                                                    .cursor_pointer()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(radius::KEYCAP))
                                                    .border_1()
                                                    .border_color(ThemeTokens::color(0x0000_0000))
                                                    .focus(|s| {
                                                        s.border_color(ThemeTokens::color(
                                                            tokens.border_focus,
                                                        ))
                                                        .bg(ThemeTokens::color(
                                                            tokens.surface_active_item,
                                                        ))
                                                    })
                                                    .hover(|s| {
                                                        s.bg(ThemeTokens::color(
                                                            tokens.surface_active_item,
                                                        ))
                                                    })
                                                    .tooltip(text_tooltip("Stop subagent", tokens))
                                                    .text_color(ThemeTokens::color(tokens.danger))
                                                    .child("Stop")
                                                    .on_key_down(cx.listener(
                                                        move |app, ev: &KeyDownEvent, _w, cx| {
                                                            if ev.keystroke.key == "enter"
                                                                || ev.keystroke.key == "space"
                                                            {
                                                                cx.stop_propagation();
                                                                app.state.request_confirmation(
                                                                    PendingConfirmation::StopAgent {
                                                                        session_id: key_stop_sid
                                                                            .clone(),
                                                                        agent_id: key_stop_aid
                                                                            .clone(),
                                                                    },
                                                                );
                                                                cx.notify();
                                                            }
                                                        },
                                                    ))
                                                    .on_click(cx.listener(
                                                        move |app, _ev, _w, cx| {
                                                            app.state.request_confirmation(
                                                                PendingConfirmation::StopAgent {
                                                                    session_id: stop_sid.clone(),
                                                                    agent_id: stop_aid.clone(),
                                                                },
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id(keyed_element_id("subagent-prompt", &agent.agent_id))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .truncate()
                                .when(!full_prompt.is_empty(), |el| {
                                    el.tooltip(text_tooltip(full_prompt, tokens))
                                })
                                .child(task_label),
                        ),
                );
            }

            if total_subagents > subagent_limit {
                let remaining = total_subagents - subagent_limit;
                let label = if remaining == 1 {
                    "Show 1 more subagent".to_string()
                } else {
                    format!("Show {remaining} more subagents")
                };
                tasks_list = tasks_list.child(
                    div()
                        .id("left-subagents-show-more")
                        .tab_index(0)
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::ROW))
                        .border_1()
                        .border_color(ThemeTokens::color(0x0000_0000))
                        .focus(|s| {
                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(label)
                        .on_key_down(cx.listener(|app, ev: &KeyDownEvent, _w, cx| {
                            if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                                cx.stop_propagation();
                                app.state.left_pane.reveal_more_subagents();
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.left_pane.reveal_more_subagents();
                            cx.notify();
                        })),
                );
            } else if subagent_limit > DEFAULT_SIDEBAR_TASK_ROWS
                && total_subagents > DEFAULT_SIDEBAR_TASK_ROWS
            {
                tasks_list = tasks_list.child(
                    div()
                        .id("left-subagents-show-less")
                        .tab_index(0)
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::ROW))
                        .border_1()
                        .border_color(ThemeTokens::color(0x0000_0000))
                        .focus(|s| {
                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Show fewer subagents")
                        .on_key_down(cx.listener(|app, ev: &KeyDownEvent, _w, cx| {
                            if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                                cx.stop_propagation();
                                app.state.left_pane.reset_subagent_limit();
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.left_pane.reset_subagent_limit();
                            cx.notify();
                        })),
                );
            }

            section = section.child(tasks_list);
        }

        Some(section.into_any_element())
    };

    let action_row_h = if state.appearance.density.is_compact() {
        26.0
    } else {
        30.0
    };

    let archived_section = if archived.is_empty() {
        None
    } else {
        let expanded = state.left_pane.show_archived;
        let archived_count = archived.len();
        let expand_progress = app.archived_expand_value.clamp(0.0, 1.0);
        let titlebar_h = if state.appearance.density.is_compact() {
            34.0
        } else {
            38.0
        };
        let top_actions_h = 8.0 + 4.0 * action_row_h + 3.0 * 2.0;
        let settings_h = 4.0 + action_row_h + 8.0;
        let archived_hdr_h = row_h + 7.0;
        let tasks_h = if tasks_section.is_some() {
            if state.left_pane.tasks_section_collapsed {
                row_h + 16.0
            } else {
                row_h + 16.0 + 140.0
            }
        } else {
            0.0
        };
        let pane_gaps_h = if tasks_section.is_some() { 24.0 } else { 16.0 };
        let available_lists_h = (window_height
            - titlebar_h
            - 8.0
            - top_actions_h
            - tasks_h
            - archived_hdr_h
            - settings_h
            - pane_gaps_h)
            .max(0.0);
        let visible_h = archived_list_height(archived_count, row_h, available_lists_h);
        let mut section = div()
            .id("archived-section")
            .flex_shrink_0()
            .pt_1()
            .flex()
            .flex_col()
            .gap_0p5();

        if expand_progress > 0.005 {
            let list_rows = archived
                .into_iter()
                .map(|s| {
                    let uid = row_uid;
                    row_uid += 1;
                    render_session_row(s, uid, true, cx)
                })
                .collect::<Vec<_>>();
            section = section.child(
                div()
                    .id("archived-expand-clip")
                    .w_full()
                    .h(px((visible_h * expand_progress).round()))
                    .overflow_hidden()
                    .opacity(expand_progress)
                    .flex()
                    .flex_col()
                    .justify_end()
                    .child(
                        div()
                            .id("archived-scroll")
                            .flex_shrink_0()
                            .relative()
                            .w_full()
                            .h(px(visible_h))
                            .overflow_y_scroll()
                            .track_scroll(&app.archived_scroll)
                            .pl(px(14.0))
                            .child(
                                div()
                                    .w_full()
                                    .pl(px(8.0))
                                    .pb(px(2.0))
                                    .border_l_1()
                                    .border_color(ThemeTokens::color(tokens.border_hairline))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .children(list_rows),
                            ),
                    ),
            );
        }

        section = section.child(
            div()
                .id("archived-hdr")
                .cursor_pointer()
                .w_full()
                .h(px(row_h))
                .px_2p5()
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .flex()
                .items_center()
                .gap_1()
                .text_size(px(font_size::SECTION_HEADER))
                .text_color(ThemeTokens::color(tokens.text_muted))
                .tooltip(text_tooltip("Toggle archived chats", tokens))
                .child(lucide_icon(
                    if expanded {
                        Icon::ChevronUp
                    } else {
                        Icon::ChevronDown
                    },
                    12.0,
                    tokens.icon_muted(),
                ))
                .child(lucide_icon(Icon::Archive, 11.0, tokens.icon_muted()))
                .child(format!("Archived ({archived_count})"))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    let next = !app.state.left_pane.show_archived;
                    app.state.left_pane.show_archived = next;
                    if next {
                        app.archived_scroll.scroll_to_bottom();
                    }
                    cx.notify();
                })),
        );

        Some(section.into_any_element())
    };

    div()
        .id("left-pane")
        .w(px(width))
        .h_full()
        .flex()
        .flex_col()
        .gap_2()
        // Top action list: New chat, Search, New project (borderless 30px rows)
        .child(
            div()
                .px_2()
                .pt_2()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .id("left-new-session")
                        .cursor_pointer()
                        .w_full()
                        .h(px(action_row_h))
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
                                .gap_2()
                                .min_w_0()
                                .child(lucide_icon(Icon::Plus, 14.0, tokens.text_secondary))
                                .child(
                                    div()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .truncate()
                                        .child("New chat"),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(state.shortcuts.label(ShortcutAction::NewSession)),
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.create_new_session(cx);
                        })),
                )
                .child(
                    div()
                        .id("left-search-palette")
                        .cursor_pointer()
                        .w_full()
                        .h(px(action_row_h))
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
                                .gap_2()
                                .min_w_0()
                                .child(lucide_icon(Icon::Search, 14.0, tokens.text_secondary))
                                .child(
                                    div()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .truncate()
                                        .child("Search"),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(state.shortcuts.label(ShortcutAction::Palette)),
                        )
                        .on_click(cx.listener(|app, _ev, window, cx| {
                            app.focus_handle.focus(window);
                            app.toggle_palette(cx);
                        })),
                )
                .child(
                    div()
                        .id("left-new-project")
                        .cursor_pointer()
                        .w_full()
                        .h(px(action_row_h))
                        .px_2p5()
                        .rounded(px(radius::ROW))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(lucide_icon(Icon::FolderPlus, 14.0, tokens.text_secondary))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child("New project"),
                        )
                        .tooltip(text_tooltip("Open or create a project folder", tokens))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.open_new_project_modal(cx);
                        })),
                )
                .child(
                    div()
                        .id("left-plugins-connections")
                        .cursor_pointer()
                        .w_full()
                        .h(px(action_row_h))
                        .px_2p5()
                        .rounded(px(radius::ROW))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(lucide_icon(Icon::Puzzle, 14.0, tokens.text_secondary))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child("Plugins & Connections"),
                        )
                        .tooltip(text_tooltip("Browse plugins and MCP connections", tokens))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.open_connections_hub(crate::connections::HubOrigin::Sidebar, cx);
                        })),
                ),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .px_2()
                .flex()
                .flex_col()
                .child(threads_section)
                .child(
                    canvas(
                        {
                            let slot = app.left_threads_scroll_bounds.clone();
                            move |bounds, _w, _cx| {
                                *slot.borrow_mut() = Some((
                                    f32::from(bounds.origin.x),
                                    f32::from(bounds.origin.y),
                                    f32::from(bounds.size.width),
                                    f32::from(bounds.size.height),
                                ));
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                ),
        )
        // Tasks & Subagents (omitted completely when empty so sessions reclaim vertical space)
        .when_some(tasks_section, |pane, section| pane.child(section))
        // Stationary bottom Archived disclosure + Settings footer flush with sidebar padding
        .child(
            div()
                .flex_shrink_0()
                .px_2()
                .pb_2()
                .pt_1()
                .flex()
                .flex_col()
                .gap_0p5()
                .when_some(archived_section, |footer, section| footer.child(section))
                .child(
                    div()
                        .id("left-settings-btn")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .w_full()
                        .h(px(action_row_h))
                        .px_2p5()
                        .rounded(px(radius::ROW))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(lucide_icon(Icon::Settings, 14.0, tokens.text_secondary))
                                .child(
                                    div()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child("Settings"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(state.shortcuts.label(ShortcutAction::Settings)),
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            let section = app.state.settings.section;
                            app.open_settings(section, cx);
                        })),
                ),
        )
}

/// Floating, smoothly animated 3-dots action menu for a thread in the left pane.
pub(crate) fn render_thread_menu_overlay(
    app: &ZealGuiApp,
    window_width: f32,
    window_height: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    let sid = app.state.left_pane.thread_menu_session_id.as_ref()?;
    let session = app.state.sessions.iter().find(|s| &s.session_id == sid)?;
    let (anchor_x, anchor_y) = app
        .state
        .left_pane
        .thread_menu_anchor
        .map(|(x, y)| (x as f32, y as f32))
        .unwrap_or((180.0, 120.0));

    let is_outside_project = session.workspace_root.trim().is_empty();
    let current_ws_norm = session
        .workspace_root
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let available_projects: Vec<(String, String)> = app
        .state
        .left_pane
        .known_projects(&app.state.sessions, &app.state.workspace_root)
        .into_iter()
        .filter(|ws| {
            is_outside_project
                || ws
                    .replace('\\', "/")
                    .trim_end_matches('/')
                    .to_ascii_lowercase()
                    != current_ws_norm
        })
        .map(|ws| {
            let label = app
                .state
                .shown_project(&ws, &app.state.left_pane.project_display_name(&ws));
            (ws, label)
        })
        .collect();
    let show_assign_option = is_outside_project || !available_projects.is_empty();
    let assign_open = app.state.left_pane.thread_menu_assign_open && show_assign_option;

    let menu_w = if assign_open { 196.0_f32 } else { 156.0_f32 };
    let extra_h = if assign_open {
        ((available_projects.len().min(6) + 1) as f32) * 26.0 + 12.0
    } else {
        0.0
    };
    let menu_h = 152.0_f32 + extra_h;
    let left_px = (anchor_x + 10.0)
        .min((window_width - menu_w - 12.0).max(8.0))
        .max(8.0);
    let top_px = (anchor_y - 8.0)
        .min((window_height - menu_h - 12.0).max(48.0))
        .max(48.0);

    let rename_sid = session.session_id.clone();
    let rename_title = session.title.clone();
    let pin_sid = session.session_id.clone();
    let next_pinned = !session.pinned;
    let is_archived = session.archived;
    let archive_sid = session.session_id.clone();
    let next_archived = !session.archived;
    let assign_sid = session.session_id.clone();
    let browse_sid = session.session_id.clone();
    let delete_sid = session.session_id.clone();
    let dur = popup_duration(app.state.appearance.reduced_motion);

    Some(
        div()
            .id("thread-menu-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.left_pane.close_thread_menu();
                cx.notify();
            }))
            .child(
                div()
                    .id("thread-menu-popover")
                    .occlude()
                    .absolute()
                    .left(px(left_px))
                    .top(px(top_px))
                    .w(px(menu_w))
                    .p_1()
                    .rounded(px(radius::POPOVER))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_subtle))
                    .bg(ThemeTokens::color(tokens.popover_bg()))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .on_click(cx.listener(|_app, _ev, _w, cx| {
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .id("thread-menu-rename")
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded_lg()
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(lucide_icon(Icon::Pencil, 12.5, tokens.text_secondary))
                            .child("Rename")
                            .on_click(cx.listener(move |app, _ev, window, cx| {
                                app.focus_handle.focus(window);
                                app.state
                                    .left_pane
                                    .start_rename(rename_sid.clone(), &rename_title);
                                app.state.input_focus = InputFocus::ThreadRename;
                                cx.notify();
                            })),
                    )
                    .when(!is_archived, |menu| {
                        menu.child(
                            div()
                                .id("thread-menu-pin")
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .rounded_lg()
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(lucide_icon(
                                    if next_pinned { Icon::Pin } else { Icon::PinOff },
                                    12.5,
                                    tokens.text_secondary,
                                ))
                                .child(if next_pinned { "Pin" } else { "Unpin" })
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.pin_session(pin_sid.clone(), next_pinned, cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("thread-menu-archive")
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded_lg()
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(lucide_icon(
                                if next_archived {
                                    Icon::Archive
                                } else {
                                    Icon::ArchiveArrowUp
                                },
                                12.5,
                                tokens.text_secondary,
                            ))
                            .child(if next_archived {
                                "Archive"
                            } else {
                                "Unarchive"
                            })
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.archive_session(archive_sid.clone(), next_archived, cx);
                            })),
                    )
                    .when(show_assign_option, |menu| {
                        let assign_label = if is_outside_project {
                            "Add to project"
                        } else {
                            "Move to project"
                        };
                        menu.child(
                            div()
                                .id("thread-menu-assign-project")
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .rounded_lg()
                                .when(assign_open, |el| {
                                    el.bg(ThemeTokens::color(tokens.surface_subtle))
                                })
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(lucide_icon(
                                            Icon::FolderPlus,
                                            12.5,
                                            tokens.text_secondary,
                                        ))
                                        .child(assign_label),
                                )
                                .child(lucide_icon(
                                    if assign_open {
                                        Icon::ChevronDown
                                    } else {
                                        Icon::ChevronRight
                                    },
                                    11.0,
                                    tokens.icon_muted(),
                                ))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.left_pane.thread_menu_assign_open =
                                        !app.state.left_pane.thread_menu_assign_open;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(assign_open, |menu| {
                        let mut proj_list = div()
                            .id("thread-menu-project-picker")
                            .max_h(px(156.0))
                            .overflow_y_scroll()
                            .pl_2()
                            .py_0p5()
                            .flex()
                            .flex_col()
                            .gap_0p5();
                        for (p_idx, (ws_root, label)) in available_projects.iter().enumerate() {
                            let target_ws = ws_root.clone();
                            let target_sid = assign_sid.clone();
                            proj_list = proj_list.child(
                                div()
                                    .id(("thread-assign-proj", p_idx))
                                    .cursor_pointer()
                                    .px_2()
                                    .py_1()
                                    .rounded(px(radius::ROW))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(lucide_icon(Icon::Folder, 11.5, tokens.icon_muted()))
                                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.assign_session_to_project(
                                            target_sid.clone(),
                                            target_ws.clone(),
                                            cx,
                                        );
                                    })),
                            );
                        }
                        let browse_sid_click = browse_sid.clone();
                        proj_list = proj_list.child(
                            div()
                                .id("thread-assign-browse-folder")
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .rounded(px(radius::ROW))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.accent_text))
                                .child(lucide_icon(Icon::FolderOpen, 11.5, tokens.accent_text))
                                .child("Choose folder…")
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.browse_and_assign_session_to_project(
                                        browse_sid_click.clone(),
                                        cx,
                                    );
                                })),
                        );
                        menu.child(proj_list)
                    })
                    .child(
                        div()
                            .id("thread-menu-delete")
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded_lg()
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child(lucide_icon(Icon::Trash, 12.5, tokens.danger))
                            .child("Delete")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.delete_session(delete_sid.clone(), cx);
                            })),
                    )
                    .with_animation(
                        "thread-menu-enter",
                        Animation::new(dur).with_easing(ease_out_cubic),
                        move |el, delta| el.opacity(delta).left(px(left_px - (1.0 - delta) * 6.0)),
                    ),
            ),
    )
}

/// Sticky floating ghost pill following the pointer while dragging a project to reorder.
pub(crate) fn render_project_drag_ghost(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
) -> Option<impl IntoElement> {
    let drag = app.project_drag.as_ref().filter(|d| d.active)?;
    let top_px = (drag.current_y - 16.0).max(44.0);
    Some(
        div()
            .id("project-drag-ghost")
            .absolute()
            .left(px(12.0))
            .top(px(top_px))
            .w(px(210.0))
            .h(px(32.0))
            .px_2p5()
            .rounded(px(radius::ROW))
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .bg(ThemeTokens::color(tokens.popover_bg()))
            .shadow(vec![BoxShadow {
                color: rgba(0x0000_0052).into(),
                offset: point(px(0.0), px(8.0)),
                blur_radius: px(20.0),
                spread_radius: px(0.0),
            }])
            .flex()
            .items_center()
            .gap_2()
            .child(lucide_icon(Icon::Folder, 13.5, tokens.text_secondary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(font_size::BASE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .truncate()
                    .child(drag.display_name.clone()),
            ),
    )
}

/// Floating, smoothly animated 3-dots action menu for a project header in the left pane.
pub(crate) fn render_project_menu_overlay(
    app: &ZealGuiApp,
    window_width: f32,
    window_height: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    let ws_root = app.state.left_pane.project_menu_workspace.clone()?;
    let display_name = app.state.left_pane.project_display_name(&ws_root);
    let is_pinned = app.state.left_pane.is_project_pinned(&ws_root);
    let (anchor_x, anchor_y) = app
        .state
        .left_pane
        .project_menu_anchor
        .unwrap_or((180, 120));

    let menu_w = PROJECT_MENU_WIDTH_PX;
    let (left_px, top_px) =
        project_menu_position((anchor_x, anchor_y), window_width, window_height);

    let pin_ws = ws_root.clone();
    let rename_ws = ws_root.clone();
    let rename_current = display_name.clone();
    let copy_name = display_name;
    let explorer_ws = ws_root.clone();
    let delete_ws = ws_root;
    let dur = popup_duration(app.state.appearance.reduced_motion);

    Some(
        div()
            .id("project-menu-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .on_click(cx.listener(|app, _ev, window, cx| {
                app.state.left_pane.close_project_menu();
                app.focus_handle.focus(window);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|app, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let px_x = f32::from(ev.position.x);
                    let px_y = f32::from(ev.position.y);
                    let headers = app.project_header_bounds.borrow();
                    let clip = *app.left_threads_scroll_bounds.borrow();
                    if let Some(target_ws) = hit_test_project_header(&headers, clip, px_x, px_y) {
                        let target_ws = target_ws.to_string();
                        drop(headers);
                        app.state.left_pane.open_project_menu(
                            target_ws,
                            (px_x.round() as i32, px_y.round() as i32),
                        );
                    } else {
                        drop(headers);
                        app.state.left_pane.close_project_menu();
                        app.focus_handle.focus(window);
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("project-menu-popover")
                    .occlude()
                    .absolute()
                    .left(px(left_px))
                    .top(px(top_px))
                    .w(px(menu_w))
                    .p_1p5()
                    .rounded(px(radius::POPOVER))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_subtle))
                    .bg(ThemeTokens::color(tokens.popover_bg()))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(|_app, _ev, _w, cx| {
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .id("project-menu-pin")
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(radius::ROW))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(lucide_icon(
                                if is_pinned { Icon::PinOff } else { Icon::Pin },
                                13.0,
                                tokens.text_secondary,
                            ))
                            .child(if is_pinned {
                                "Unpin project"
                            } else {
                                "Pin project"
                            })
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.state.left_pane.toggle_pin_project(&pin_ws);
                                app.state.left_pane.close_project_menu();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("project-menu-rename")
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(radius::ROW))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(lucide_icon(Icon::Pencil, 13.0, tokens.text_secondary))
                            .child("Rename project")
                            .on_click(cx.listener(move |app, _ev, window, cx| {
                                app.focus_handle.focus(window);
                                app.state
                                    .left_pane
                                    .start_project_rename(rename_ws.clone(), &rename_current);
                                app.state.input_focus = InputFocus::ProjectRename;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("project-menu-copy-name")
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(radius::ROW))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(lucide_icon(Icon::Copy, 13.0, tokens.text_secondary))
                            .child("Copy project name")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.copy_project_name(copy_name.clone(), cx);
                            })),
                    )
                    .child(
                        div()
                            .id("project-menu-explorer")
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(radius::ROW))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(lucide_icon(Icon::FolderOpen, 13.0, tokens.text_secondary))
                            .child("Show in File Explorer")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.open_project_in_explorer(&explorer_ws, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("project-menu-delete")
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(radius::ROW))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child(lucide_icon(Icon::Trash, 13.0, tokens.danger))
                            .child("Delete project")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.request_delete_project(delete_ws.clone(), cx);
                            })),
                    )
                    .with_animation(
                        "project-menu-enter",
                        Animation::new(dur).with_easing(ease_out_cubic),
                        move |el, delta| el.opacity(delta).left(px(left_px - (1.0 - delta) * 6.0)),
                    ),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_row_indicator_applies_delay_and_status_mapping() {
        let start = Instant::now();
        assert_eq!(
            sidebar_row_indicator(SessionActivity::Idle, None, start),
            SidebarRowIndicator::Timestamp
        );
        assert_eq!(
            sidebar_row_indicator(
                SessionActivity::Working,
                Some(start),
                start + Duration::from_millis(179)
            ),
            SidebarRowIndicator::Timestamp
        );
        assert_eq!(
            sidebar_row_indicator(
                SessionActivity::Working,
                Some(start),
                start + Duration::from_millis(180)
            ),
            SidebarRowIndicator::Working { started_at: start }
        );
        assert_eq!(
            sidebar_row_indicator(SessionActivity::Completed, None, start),
            SidebarRowIndicator::Completed
        );
        assert_eq!(
            sidebar_row_indicator(SessionActivity::WaitingApproval, None, start),
            SidebarRowIndicator::Attention("Waiting for approval")
        );
        assert_eq!(
            sidebar_row_indicator(SessionActivity::Paused, None, start),
            SidebarRowIndicator::Attention("Paused")
        );
        assert_eq!(
            sidebar_row_indicator(SessionActivity::Interrupted, None, start),
            SidebarRowIndicator::Attention("Interrupted")
        );
        assert_eq!(
            sidebar_row_indicator(SessionActivity::Failed, None, start),
            SidebarRowIndicator::Attention("Failed")
        );
    }
}
