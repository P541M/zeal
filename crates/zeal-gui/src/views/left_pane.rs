//! Collapsible Left Pane: Workspaces & Threads (virtualized), Background Tasks,
//! Delegated Subagents, and live Provider/ACP health badges.

use crate::actions::{InputFocus, PendingConfirmation, sanitize_single_line};
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::right_pane::{LeftPaneState, format_relative_time, is_running, session_activity_ts};
use crate::shortcuts::ShortcutAction;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Animation, AnimationExt, ClickEvent, Context, FontWeight, IntoElement, ParentElement, Styled,
    div, prelude::*, px, uniform_list,
};
use std::time::{SystemTime, UNIX_EPOCH};
use zeal_protocol::TaskStatus;

/// Most tasks and subagents that are drawn.
const MAX_ROWS: usize = 50;

#[derive(Clone)]
enum ThreadListRow {
    PinnedHeader,
    WorkspaceHeader {
        workspace_root: String,
        display_name: String,
        pinned: bool,
    },
    ArchivedHeader {
        count: usize,
        expanded: bool,
    },
    Session {
        session_id: String,
        title: String,
        relative_time: String,
        active: bool,
    },
}

pub(crate) fn render_left_pane(
    app: &ZealGuiApp,
    width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let pinned = state.left_pane.pinned_sessions(&state.sessions);
    let grouped = state
        .left_pane
        .unpinned_sessions_by_workspace(&state.sessions);
    let archived = state.left_pane.archived_sessions(&state.sessions);
    let mut rows: Vec<ThreadListRow> = Vec::new();
    if !pinned.is_empty() {
        rows.push(ThreadListRow::PinnedHeader);
        for s in pinned {
            rows.push(ThreadListRow::Session {
                session_id: s.session_id.clone(),
                title: sanitize_single_line(&s.title),
                relative_time: format_relative_time(session_activity_ts(s), now_unix),
                active: state.active_session_id.as_deref() == Some(s.session_id.as_str()),
            });
        }
    }
    for (ws_root, sessions) in grouped {
        let display_name = state.left_pane.project_display_name(&ws_root);
        let pinned = state.left_pane.is_project_pinned(&ws_root);
        rows.push(ThreadListRow::WorkspaceHeader {
            workspace_root: ws_root,
            display_name,
            pinned,
        });
        for s in sessions {
            rows.push(ThreadListRow::Session {
                session_id: s.session_id.clone(),
                title: sanitize_single_line(&s.title),
                relative_time: format_relative_time(session_activity_ts(s), now_unix),
                active: state.active_session_id.as_deref() == Some(s.session_id.as_str()),
            });
        }
    }
    if !archived.is_empty() {
        let expanded = state.left_pane.show_archived;
        rows.push(ThreadListRow::ArchivedHeader {
            count: archived.len(),
            expanded,
        });
        if expanded {
            for s in archived {
                rows.push(ThreadListRow::Session {
                    session_id: s.session_id.clone(),
                    title: sanitize_single_line(&s.title),
                    relative_time: format_relative_time(session_activity_ts(s), now_unix),
                    active: state.active_session_id.as_deref() == Some(s.session_id.as_str()),
                });
            }
        }
    }

    let row_count = rows.len();
    let tokens_copy = *tokens;
    let open_menu_sid = state.left_pane.thread_menu_session_id.clone();
    let open_proj_ws = state.left_pane.project_menu_workspace.clone();
    let renaming_sid = state.left_pane.renaming_session_id.clone();
    let rename_draft = state.left_pane.rename_draft.clone();
    let renaming_proj_ws = state.left_pane.renaming_project_workspace.clone();
    let proj_rename_draft = state.left_pane.project_rename_draft.clone();
    let caret_visible = app.caret_visible;
    let row_h = if state.appearance.density.is_compact() {
        24.0
    } else {
        30.0
    };

    let threads_section = if row_count == 0 {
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
        uniform_list(
            "left-threads-list",
            row_count,
            cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|idx| match &rows[idx] {
                        ThreadListRow::PinnedHeader => div()
                            .id(("pinned-hdr", idx))
                            .w_full()
                            .h(px(row_h))
                            .px_2p5()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(font_size::SECTION_HEADER))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                            .child(lucide_icon(Icon::Pin, 11.0, tokens_copy.text_muted))
                            .child("Pinned")
                            .into_any_element(),
                        ThreadListRow::WorkspaceHeader {
                            workspace_root,
                            display_name,
                            pinned,
                        } => {
                            let is_renaming =
                                renaming_proj_ws.as_deref() == Some(workspace_root.as_str());
                            if is_renaming {
                                let draft_display = if proj_rename_draft.is_empty() {
                                    "Project name…".to_string()
                                } else {
                                    sanitize_single_line(&proj_rename_draft)
                                };
                                return div()
                                    .id(("ws-rename-row", idx))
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
                                            .border_color(ThemeTokens::color(
                                                tokens_copy.border_focus,
                                            ))
                                            .bg(ThemeTokens::color(tokens_copy.surface_canvas))
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(
                                                if proj_rename_draft.is_empty() {
                                                    tokens_copy.text_muted
                                                } else {
                                                    tokens_copy.text_primary
                                                },
                                            ))
                                            .when(proj_rename_draft.is_empty(), |row| {
                                                row.child(caret_bar(
                                                    caret_visible,
                                                    13.0,
                                                    &tokens_copy,
                                                ))
                                                .child(draft_display.clone())
                                            })
                                            .when(!proj_rename_draft.is_empty(), |row| {
                                                row.child(
                                                    div().min_w_0().truncate().child(draft_display),
                                                )
                                                .child(caret_bar(caret_visible, 13.0, &tokens_copy))
                                            }),
                                    )
                                    .into_any_element();
                            }

                            let grp = format!("ws-hdr-grp-{idx}");
                            let ws_for_plus = workspace_root.clone();
                            let ws_for_menu = workspace_root.clone();
                            let menu_open =
                                open_proj_ws.as_deref() == Some(workspace_root.as_str());
                            div()
                                .id(("ws-hdr", idx))
                                .group(grp.clone())
                                .w_full()
                                .h(px(row_h))
                                .px_2p5()
                                .rounded(px(radius::ROW))
                                .hover(|s| s.bg(ThemeTokens::color(tokens_copy.surface_row_hover)))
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
                                        .gap_1p5()
                                        .when(*pinned, |row| {
                                            row.child(lucide_icon(
                                                Icon::Pin,
                                                11.0,
                                                tokens_copy.accent_text,
                                            ))
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_size(px(font_size::SECTION_HEADER))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(
                                                    tokens_copy.text_muted,
                                                ))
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
                                                .id(("ws-new-chat-btn", idx))
                                                .cursor_pointer()
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded(px(radius::KEYCAP))
                                                .hover(|s| {
                                                    s.bg(ThemeTokens::color(
                                                        tokens_copy.surface_subtle,
                                                    ))
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .tooltip(text_tooltip(
                                                    "New chat in project",
                                                    &tokens_copy,
                                                ))
                                                .child(lucide_icon(
                                                    Icon::Plus,
                                                    12.5,
                                                    tokens_copy.text_secondary,
                                                ))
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
                                                .id(("ws-menu-btn", idx))
                                                .cursor_pointer()
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded(px(radius::KEYCAP))
                                                .hover(|s| {
                                                    s.bg(ThemeTokens::color(
                                                        tokens_copy.surface_subtle,
                                                    ))
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .tooltip(text_tooltip(
                                                    "Project options",
                                                    &tokens_copy,
                                                ))
                                                .child(lucide_icon(
                                                    Icon::Ellipsis,
                                                    12.5,
                                                    tokens_copy.text_secondary,
                                                ))
                                                .on_click(cx.listener(
                                                    move |app, ev: &ClickEvent, _w, cx| {
                                                        cx.stop_propagation();
                                                        app.state.left_pane.close_thread_menu();
                                                        if app
                                                            .state
                                                            .left_pane
                                                            .project_menu_workspace
                                                            .as_deref()
                                                            == Some(ws_for_menu.as_str())
                                                        {
                                                            app.state
                                                                .left_pane
                                                                .close_project_menu();
                                                        } else {
                                                            let pos = ev.position();
                                                            app.state
                                                                .left_pane
                                                                .project_menu_workspace =
                                                                Some(ws_for_menu.clone());
                                                            app.state
                                                                .left_pane
                                                                .project_menu_anchor = Some((
                                                                f32::from(pos.x).round() as i32,
                                                                f32::from(pos.y).round() as i32,
                                                            ));
                                                        }
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                )
                                .into_any_element()
                        }
                        ThreadListRow::ArchivedHeader { count, expanded } => div()
                            .id(("archived-hdr", idx))
                            .cursor_pointer()
                            .w_full()
                            .h(px(row_h))
                            .px_2p5()
                            .rounded(px(radius::ROW))
                            .hover(|s| s.bg(ThemeTokens::color(tokens_copy.surface_subtle)))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(font_size::SECTION_HEADER))
                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                            .child(lucide_icon(
                                if *expanded {
                                    Icon::ChevronDown
                                } else {
                                    Icon::ChevronRight
                                },
                                12.0,
                                tokens_copy.text_muted,
                            ))
                            .child(lucide_icon(Icon::Archive, 11.0, tokens_copy.text_muted))
                            .child(format!("Archived ({count})"))
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.state.left_pane.show_archived =
                                    !app.state.left_pane.show_archived;
                                cx.notify();
                            }))
                            .into_any_element(),
                        ThreadListRow::Session {
                            session_id,
                            title,
                            relative_time,
                            active,
                        } => {
                            let is_renaming = renaming_sid.as_deref() == Some(session_id.as_str());
                            if is_renaming {
                                let draft_display = if rename_draft.is_empty() {
                                    "Enter title…".to_string()
                                } else {
                                    sanitize_single_line(&rename_draft)
                                };
                                return div()
                                    .id(("thread-rename-row", idx))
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
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(ThemeTokens::color(
                                                tokens_copy.border_hairline,
                                            ))
                                            .bg(ThemeTokens::color(tokens_copy.bg_canvas))
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(
                                                if rename_draft.is_empty() {
                                                    tokens_copy.text_muted
                                                } else {
                                                    tokens_copy.text_primary
                                                },
                                            ))
                                            .when(rename_draft.is_empty(), |row| {
                                                row.child(caret_bar(
                                                    caret_visible,
                                                    13.0,
                                                    &tokens_copy,
                                                ))
                                                .child(draft_display.clone())
                                            })
                                            .when(!rename_draft.is_empty(), |row| {
                                                row.child(
                                                    div().min_w_0().truncate().child(draft_display),
                                                )
                                                .child(caret_bar(caret_visible, 13.0, &tokens_copy))
                                            }),
                                    )
                                    .into_any_element();
                            }

                            let sid = session_id.clone();
                            let menu_sid = session_id.clone();
                            let menu_open = open_menu_sid.as_deref() == Some(session_id.as_str());
                            let grp = format!("thread-row-grp-{idx}");
                            div()
                                .id(("thread-row", idx))
                                .group(grp.clone())
                                .cursor_pointer()
                                .w_full()
                                .h(px(row_h))
                                .px_2p5()
                                .rounded(px(radius::ROW))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1p5()
                                .when(*active, |row| {
                                    row.bg(ThemeTokens::color(tokens_copy.surface_active_item))
                                })
                                .when(!*active, |row| {
                                    row.hover(|s| {
                                        s.bg(ThemeTokens::color(tokens_copy.surface_subtle))
                                    })
                                })
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.left_pane.close_thread_menu();
                                    app.switch_to_session(sid.clone(), cx);
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(if *active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(ThemeTokens::color(if *active {
                                            tokens_copy.text_primary
                                        } else {
                                            tokens_copy.text_secondary
                                        }))
                                        .truncate()
                                        .child(title.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens_copy.text_muted,
                                                ))
                                                .child(relative_time.clone()),
                                        )
                                        .child(
                                            div()
                                                .id(("thread-menu-btn", idx))
                                                .cursor_pointer()
                                                .p_0p5()
                                                .rounded_md()
                                                .tooltip(text_tooltip("Chat options", &tokens_copy))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .opacity(if menu_open { 1.0 } else { 0.0 })
                                                .group_hover(grp, |s| s.opacity(1.0))
                                                .hover(|s| {
                                                    s.bg(ThemeTokens::color(tokens_copy.bg_pill))
                                                })
                                                .child(lucide_icon(
                                                    Icon::Ellipsis,
                                                    13.0,
                                                    tokens_copy.text_secondary,
                                                ))
                                                .on_click(cx.listener(
                                                    move |app, ev: &ClickEvent, _w, cx| {
                                                        cx.stop_propagation();
                                                        if app
                                                            .state
                                                            .left_pane
                                                            .thread_menu_session_id
                                                            .as_deref()
                                                            == Some(menu_sid.as_str())
                                                        {
                                                            app.state.left_pane.close_thread_menu();
                                                        } else {
                                                            let pos = ev.position();
                                                            app.state
                                                                .left_pane
                                                                .thread_menu_session_id =
                                                                Some(menu_sid.clone());
                                                            app.state
                                                                .left_pane
                                                                .thread_menu_anchor = Some((
                                                                f32::from(pos.x).round() as i32,
                                                                f32::from(pos.y).round() as i32,
                                                            ));
                                                        }
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                )
                                .into_any_element()
                        }
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .w_full()
        .into_any_element()
    };

    let mut tasks_list = div()
        .id("left-tasks-scroll")
        .max_h(px(220.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_1();
    if state.left_pane.tasks.is_empty() && state.left_pane.subagents.is_empty() {
        tasks_list = tasks_list.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No tasks or subagents"),
        );
    } else {
        for (idx, task) in state
            .left_pane
            .ordered_tasks()
            .into_iter()
            .take(MAX_ROWS)
            .enumerate()
        {
            let status_color = match task.status {
                TaskStatus::Running => tokens.accent,
                TaskStatus::Parked => tokens.warning,
                TaskStatus::Done => tokens.success,
                TaskStatus::Failed => tokens.danger,
                TaskStatus::Queued | TaskStatus::Cancelled => tokens.text_muted,
            };
            let task_id = task.id.clone();
            let attach_sid = task.session_id.clone();
            let can_cancel = matches!(
                task.status,
                TaskStatus::Queued | TaskStatus::Running | TaskStatus::Parked
            );
            let prompt = sanitize_single_line(task.prompt.lines().next().unwrap_or(""));
            tasks_list = tasks_list.child(
                div()
                    .id(("left-task", idx))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(status_color))
                                    .child(task.status.as_str().to_string()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .when_some(attach_sid, |row, sid| {
                                        row.child(
                                            div()
                                                .id(("task-attach", idx))
                                                .cursor_pointer()
                                                .px_1()
                                                .rounded_sm()
                                                .tooltip(text_tooltip("Open task session", tokens))
                                                .bg(ThemeTokens::color(tokens.bg_pill))
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child("Open")
                                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                    app.switch_to_session(sid.clone(), cx);
                                                })),
                                        )
                                    })
                                    .when(can_cancel, |row| {
                                        row.child(
                                            div()
                                                .id(("task-cancel", idx))
                                                .cursor_pointer()
                                                .p_0p5()
                                                .rounded_sm()
                                                .tooltip(text_tooltip(
                                                    "Cancel background task",
                                                    tokens,
                                                ))
                                                .bg(ThemeTokens::color(tokens.bg_pill))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(lucide_icon(Icon::X, 12.0, tokens.danger))
                                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                    app.send(
                                                        LeftPaneState::build_cancel_task_command(
                                                            &task_id,
                                                        ),
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .truncate()
                            .child(prompt),
                    ),
            );
        }

        for (idx, agent) in state
            .left_pane
            .ordered_subagents()
            .into_iter()
            .take(MAX_ROWS)
            .enumerate()
        {
            let open_sid = agent.session_id.clone();
            let stop_sid = agent.session_id.clone();
            tasks_list = tasks_list.child(
                div()
                    .id(("left-subagent", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .truncate()
                            .child(format!(
                                "{} · {}",
                                agent.backend.as_str(),
                                sanitize_single_line(&agent.agent_id)
                            )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child(sanitize_single_line(&agent.status))
                            .child(
                                div()
                                    .id(("subagent-open", idx))
                                    .cursor_pointer()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Open")
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.switch_to_session(open_sid.clone(), cx);
                                    })),
                            )
                            .when(is_running(agent), |row| {
                                row.child(
                                    div()
                                        .id(("subagent-stop", idx))
                                        .cursor_pointer()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(ThemeTokens::color(tokens.bg_pill))
                                        .text_color(ThemeTokens::color(tokens.danger))
                                        .child("Stop")
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            app.state.request_confirmation(
                                                PendingConfirmation::StopAgents {
                                                    session_id: stop_sid.clone(),
                                                },
                                            );
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            );
        }
    }

    let action_row_h = if state.appearance.density.is_compact() {
        26.0
    } else {
        30.0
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
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .px_2()
                .flex()
                .flex_col()
                .child(threads_section),
        )
        // Tasks & Subagents
        .child(
            div()
                .px_2p5()
                .py_1p5()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(font_size::SECTION_HEADER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Tasks & Subagents"),
                )
                .child(tasks_list),
        )
        // Clean, unboxed bottom Settings footer row flush with sidebar padding
        .child(
            div().px_2().pb_2().pt_1().child(
                div()
                    .id("left-settings-btn")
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

    let menu_w = 134.0_f32;
    let menu_h = 120.0_f32;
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
        .map(|(x, y)| (x as f32, y as f32))
        .unwrap_or((180.0, 120.0));

    let menu_w = 186.0_f32;
    let menu_h = 166.0_f32;
    let left_px = (anchor_x + 8.0)
        .min((window_width - menu_w - 12.0).max(8.0))
        .max(8.0);
    let top_px = (anchor_y - 8.0)
        .min((window_height - menu_h - 12.0).max(48.0))
        .max(48.0);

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
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.left_pane.close_project_menu();
                cx.notify();
            }))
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
