//! Collapsible Left Pane: Workspaces & Threads (virtualized), Background Tasks,
//! Delegated Subagents, and live Provider/ACP health badges.

use crate::actions::{InputFocus, KeyTarget, PendingConfirmation, sanitize_single_line};
use crate::right_pane::{LeftPaneState, is_running};
use crate::shortcuts::ShortcutAction;
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px, uniform_list};
use std::time::{SystemTime, UNIX_EPOCH};
use zeal_protocol::{ProviderHealthStatus, TaskStatus};

/// Most tasks and subagents that are drawn.
const MAX_ROWS: usize = 50;

#[derive(Clone)]
enum ThreadListRow {
    WorkspaceHeader(String),
    Session {
        session_id: String,
        title: String,
        backend: String,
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
    let filter = &state.left_pane.thread_filter;
    let grouped = state.left_pane.sessions_by_workspace(&state.sessions);
    let mut rows: Vec<ThreadListRow> = Vec::new();
    for (ws_root, sessions) in grouped {
        let ws_name = std::path::Path::new(&ws_root)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or(ws_root);
        rows.push(ThreadListRow::WorkspaceHeader(sanitize_single_line(
            &ws_name,
        )));
        for s in sessions {
            rows.push(ThreadListRow::Session {
                session_id: s.session_id.clone(),
                title: sanitize_single_line(&s.title),
                backend: s.active_backend.as_str().to_string(),
                active: state.active_session_id.as_deref() == Some(s.session_id.as_str()),
            });
        }
    }

    let row_count = rows.len();
    let tokens_copy = *tokens;
    let row_h = if state.appearance.density.is_compact() {
        22.0
    } else {
        28.0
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
                "No threads yet"
            } else {
                "No matching threads"
            })
            .into_any_element()
    } else {
        uniform_list(
            "left-threads-list",
            row_count,
            cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|idx| match &rows[idx] {
                        ThreadListRow::WorkspaceHeader(name) => div()
                            .id(("ws-hdr", idx))
                            .w_full()
                            .h(px(row_h))
                            .px_2()
                            .flex()
                            .items_center()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens_copy.text_muted))
                            .truncate()
                            .child(name.clone())
                            .into_any_element(),
                        ThreadListRow::Session {
                            session_id,
                            title,
                            backend,
                            active,
                        } => {
                            let sid = session_id.clone();
                            div()
                                .id(("thread-row", idx))
                                .cursor_pointer()
                                .w_full()
                                .h(px(row_h))
                                .px_2()
                                .rounded_md()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .bg(ThemeTokens::color(if *active {
                                    tokens_copy.accent_soft
                                } else {
                                    tokens_copy.bg_surface
                                }))
                                .hover(|s| {
                                    s.bg(ThemeTokens::color(tokens_copy.bg_surface_elevated))
                                })
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.switch_to_session(sid.clone(), cx);
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                        .truncate()
                                        .child(title.clone()),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .rounded_sm()
                                        .bg(ThemeTokens::color(tokens_copy.bg_pill))
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                        .child(backend.clone()),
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

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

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
                                                .px_1()
                                                .rounded_sm()
                                                .bg(ThemeTokens::color(tokens.bg_pill))
                                                .text_xs()
                                                .text_color(ThemeTokens::color(tokens.danger))
                                                .child("×")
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

    let mut health_list = div().flex().flex_col().gap_1();
    if state.left_pane.providers.is_empty() {
        health_list = health_list.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No provider status yet"),
        );
    } else {
        for (idx, entry) in state.left_pane.providers.iter().enumerate() {
            let label = match entry.acp_agent.as_deref() {
                Some(acp) => format!("{}:{}", entry.backend.as_str(), sanitize_single_line(acp)),
                None => entry.backend.as_str().to_string(),
            };
            let (badge, color) = match &entry.status {
                ProviderHealthStatus::Ready => ("Ready".to_string(), tokens.success),
                ProviderHealthStatus::RateLimited { reset_at_unix } => {
                    let wait = reset_at_unix
                        .map(|ts| (ts - now_unix).max(0))
                        .map(|secs| {
                            if secs >= 60 {
                                format!("Limit {}m", secs / 60)
                            } else {
                                format!("Limit {secs}s")
                            }
                        })
                        .unwrap_or_else(|| "Rate limited".to_string());
                    (wait, tokens.warning)
                }
                ProviderHealthStatus::Unavailable { .. } => {
                    ("Unavailable".to_string(), tokens.danger)
                }
            };
            health_list = health_list.child(
                div()
                    .id(("provider-health", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .truncate()
                            .child(label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(color))
                            .child(badge),
                    ),
            );
        }
    }

    div()
        .id("left-pane")
        .w(px(width))
        .h_full()
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        // Threads header + New Chat button
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Workspaces & Threads"),
                )
                .child(
                    div()
                        .id("left-new-session")
                        .cursor_pointer()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("+ New")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.create_new_session(cx);
                        })),
                ),
        )
        .child(
            div()
                .id("thread-filter")
                .cursor_text()
                .mx_2()
                .mt_1()
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(ThemeTokens::color(
                    if state.key_target() == KeyTarget::ThreadFilter {
                        tokens.accent
                    } else {
                        tokens.border_hairline
                    },
                ))
                .text_xs()
                .truncate()
                .text_color(ThemeTokens::color(if filter.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .child(if filter.is_empty() {
                    "Filter threads…".to_string()
                } else {
                    filter.clone()
                })
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.search_open = false;
                    app.state.input_focus = InputFocus::ThreadFilter;
                    cx.notify();
                })),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .p_1()
                .flex()
                .flex_col()
                .child(threads_section),
        )
        // Tasks & Subagents
        .child(
            div()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Tasks & Subagents"),
                )
                .child(tasks_list),
        )
        // Provider health
        .child(
            div()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Providers"),
                )
                .child(health_list),
        )
        // Settings gear trigger
        .child(
            div()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .p_2()
                .child(
                    div()
                        .id("left-settings-btn")
                        .cursor_pointer()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("⚙ Settings")
                        .child(
                            div()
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
