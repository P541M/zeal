//! Collapsible session Activity popover anchored top-right inside the conversation canvas.

use crate::actions::{InputFocus, sanitize_single_line};
use crate::activity_model::{subagent_status_label, task_status_label};
use crate::icons::{Icon, lucide_icon};
use crate::state::{
    ACTIVITY_TOP_INSET_PX, ActivityAction, ActivityRow, ActivityState, ActivityStatusKind,
    format_elapsed,
};
use crate::theme::{ThemeTokens, font_size, radius, space};
use crate::views::right_pane::middle_elide;
use crate::views::{ZealGuiApp, text_tooltip};
use gpui::{
    BoxShadow, Context, FontWeight, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    Styled, div, point, prelude::*, px, rgba,
};
use zeal_protocol::{SubagentStatus, TaskStatus};

pub(crate) fn status_color(kind: ActivityStatusKind, tokens: &ThemeTokens) -> u32 {
    match kind {
        ActivityStatusKind::WaitingApproval | ActivityStatusKind::Interrupted => tokens.warning,
        ActivityStatusKind::Failed => tokens.danger,
        ActivityStatusKind::Cancelled => tokens.text_secondary,
        ActivityStatusKind::Working => tokens.accent_text,
        ActivityStatusKind::Idle => tokens.text_secondary,
    }
}

pub(crate) fn status_icon(kind: ActivityStatusKind) -> Icon {
    match kind {
        ActivityStatusKind::WaitingApproval => Icon::ShieldExclamationPoint,
        ActivityStatusKind::Failed | ActivityStatusKind::Interrupted => {
            Icon::TriangleExclamationPoint
        }
        ActivityStatusKind::Cancelled => Icon::X,
        ActivityStatusKind::Working => Icon::Activity,
        ActivityStatusKind::Idle => Icon::Clock,
    }
}

/// Renders the raised Activity popover anchored top-right inside the conversation
/// area. Returns `None` when completely hidden (animation progress `<= 0.005`).
pub(crate) fn render_activity_popover(
    app: &ZealGuiApp,
    conversation_width: f32,
    conversation_height: f32,
    progress: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    if progress <= 0.005 {
        return None;
    }

    let width = ActivityState::popover_width(conversation_width);
    let max_height = ActivityState::popover_max_height(conversation_height);
    if width <= 0.0 || max_height <= 0.0 {
        return None;
    }

    let pinned = app.state.activity.pinned;
    let panel_focused = app.state.input_focus == InputFocus::ActivityPanel;
    let rows = app.state.activity_rows();
    let offset_y = (1.0 - progress.clamp(0.0, 1.0)) * -6.0;

    let mut body = div()
        .id("activity-popover-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .px(px(space::MD))
        .pb(px(space::MD));

    if rows.is_empty() {
        body = body.child(
            div()
                .py(px(space::SM))
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("No active session."),
        );
    } else {
        for (idx, row) in rows.into_iter().enumerate() {
            body = body.child(render_activity_row(idx, row, tokens, cx));
        }
    }

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(space::SM))
        .px(px(space::MD))
        .pt(px(space::SM))
        .pb(px(space::SM))
        .border_b_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::SM))
                .min_w_0()
                .child(lucide_icon(Icon::Activity, 14.0, tokens.text_secondary))
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Activity"),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .flex_shrink_0()
                .child(
                    header_icon_btn("activity-refresh", Icon::RotateCcw, false, tokens)
                        .tooltip(text_tooltip("Refresh activity", tokens))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.dispatch_activity_action(ActivityAction::Refresh, cx);
                        })),
                )
                .child(
                    header_icon_btn(
                        "activity-pin",
                        if pinned { Icon::PinOff } else { Icon::Pin },
                        pinned,
                        tokens,
                    )
                    .tooltip(text_tooltip(
                        if pinned {
                            "Unpin Activity"
                        } else {
                            "Pin Activity"
                        },
                        tokens,
                    ))
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.toggle_activity_pin(cx);
                    })),
                )
                .child(
                    header_icon_btn("activity-collapse", Icon::Minus, false, tokens)
                        .tooltip(text_tooltip("Collapse Activity", tokens))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.collapse_activity(cx);
                        })),
                )
                .child(
                    header_icon_btn("activity-close", Icon::X, false, tokens)
                        .tooltip(text_tooltip("Close Activity (Esc)", tokens))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.close_activity(cx);
                        })),
                ),
        );

    Some(
        div()
            .id("activity-popover")
            .occlude()
            .absolute()
            .top(px(ACTIVITY_TOP_INSET_PX + offset_y))
            .right(px(space::SM))
            .w(px(width))
            .max_h(px(max_height))
            .opacity(progress.clamp(0.0, 1.0))
            .rounded(px(radius::POPOVER))
            .border_1()
            .border_color(ThemeTokens::color(if panel_focused {
                tokens.border_focus
            } else {
                tokens.border_subtle
            }))
            .bg(ThemeTokens::color(tokens.popover_bg()))
            .shadow(vec![BoxShadow {
                color: rgba(0x0000_0040).into(),
                offset: point(px(0.0), px(8.0)),
                blur_radius: px(24.0),
                spread_radius: px(0.0),
            }])
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _ev: &MouseDownEvent, _w, cx| {
                    cx.stop_propagation();
                    app.state.input_focus = InputFocus::ActivityPanel;
                    cx.notify();
                }),
            )
            .child(header)
            .child(body),
    )
}

fn header_icon_btn(
    id: &'static str,
    icon: Icon,
    active: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let fg = if active {
        tokens.accent_text
    } else {
        tokens.text_secondary
    };
    div()
        .id(id)
        .cursor_pointer()
        .size(px(24.0))
        .rounded(px(radius::CONTROL))
        .when(active, |el| el.bg(ThemeTokens::color(tokens.accent_soft)))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
        .flex()
        .items_center()
        .justify_center()
        .child(lucide_icon(icon, 13.0, fg))
}

fn render_activity_row(
    idx: usize,
    row: ActivityRow,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::AnyElement {
    match row {
        ActivityRow::Status {
            kind,
            label,
            elapsed_secs,
        } => {
            let fg = status_color(kind, tokens);
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .py(px(space::SM))
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(match kind {
                    ActivityStatusKind::WaitingApproval | ActivityStatusKind::Interrupted => {
                        tokens.status_warning_bg
                    }
                    ActivityStatusKind::Failed => tokens.status_danger_bg,
                    ActivityStatusKind::Working => tokens.accent_soft,
                    ActivityStatusKind::Cancelled | ActivityStatusKind::Idle => {
                        tokens.surface_row_hover
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .min_w_0()
                        .child(lucide_icon(status_icon(kind), 13.5, fg))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(fg))
                                .child(sanitize_single_line(&label)),
                        ),
                )
                .when_some(elapsed_secs, |el, secs| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format_elapsed(secs)),
                    )
                })
                .into_any_element()
        }
        ActivityRow::Checkout {
            project_name,
            branch,
            mode_label,
            path,
        } => {
            let full_path = sanitize_single_line(&path);
            let elided_path = middle_elide(&full_path, 38);
            let heading = match branch {
                Some(ref b) if !b.is_empty() => format!(
                    "{} / {}",
                    sanitize_single_line(&project_name),
                    sanitize_single_line(b)
                ),
                _ => sanitize_single_line(&project_name),
            };
            div()
                .id(("activity-checkout", idx))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px(px(space::SM))
                .py(px(space::SM))
                .rounded(px(radius::ROW))
                .tooltip(text_tooltip(full_path, tokens))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(space::SM))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(space::XS))
                                .min_w_0()
                                .child(lucide_icon(Icon::GitBranch, 12.5, tokens.text_secondary))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(heading),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(mode_label),
                        ),
                )
                .child(
                    div()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .truncate()
                        .child(elided_path),
                )
                .into_any_element()
        }
        ActivityRow::Changes {
            file_count,
            added_lines,
            removed_lines,
            index_only_count,
        } => {
            let noun = if file_count == 1 { "file" } else { "files" };
            let summary = if index_only_count > 0 {
                format!("{file_count} {noun} · {index_only_count} staged")
            } else {
                format!("{file_count} {noun}")
            };
            div()
                .id(("activity-changes", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .py(px(space::SM))
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .tooltip(text_tooltip("Open Review diff", tokens))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.dispatch_activity_action(ActivityAction::OpenReview, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .min_w_0()
                        .child(lucide_icon(Icon::FileDiff, 13.0, tokens.text_secondary))
                        .child(
                            div()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Changes"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .flex_shrink_0()
                        .text_size(px(font_size::TRIGGER))
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(summary),
                        )
                        .when(added_lines > 0, |el| {
                            el.child(
                                div()
                                    .text_color(ThemeTokens::color(tokens.success))
                                    .child(format!("+{added_lines}")),
                            )
                        })
                        .when(removed_lines > 0, |el| {
                            el.child(
                                div()
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .child(format!("−{removed_lines}")),
                            )
                        })
                        .child(lucide_icon(Icon::ChevronRight, 12.0, tokens.text_secondary)),
                )
                .into_any_element()
        }
        ActivityRow::PullRequest(pr) => {
            let url = pr.url.clone();
            let review_key = pr.key.clone();
            let title = middle_elide(&sanitize_single_line(&pr.title), 28);
            div()
                .id(("activity-pr", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .py(px(space::SM))
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .tooltip(text_tooltip(sanitize_single_line(&pr.url), tokens))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.dispatch_activity_action(ActivityAction::OpenPull(url.clone()), cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("#{}", pr.number)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .flex_shrink_0()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(sanitize_single_line(&pr.status_label))
                        .child(
                            div()
                                .id(("activity-pr-review", idx))
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(radius::CONTROL))
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                                .text_size(px(font_size::CAPTION))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .tooltip(text_tooltip("Open PR review in Zeal", tokens))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    app.dispatch_activity_action(
                                        ActivityAction::ReviewPull(review_key.clone()),
                                        cx,
                                    );
                                }))
                                .child("Review"),
                        )
                        .child(lucide_icon(Icon::ChevronRight, 12.0, tokens.text_secondary)),
                )
                .into_any_element()
        }
        ActivityRow::LinkPr => div()
            .id(("activity-link-pr", idx))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(space::SM))
            .px(px(space::SM))
            .py(px(space::SM))
            .rounded(px(radius::ROW))
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            .tooltip(text_tooltip("Link a GitHub pull request", tokens))
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.dispatch_activity_action(ActivityAction::LinkPull, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::SM))
                    .child(lucide_icon(Icon::Plus, 13.0, tokens.text_secondary))
                    .child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child("Link PR"),
                    ),
            )
            .child(lucide_icon(Icon::ChevronRight, 12.0, tokens.text_secondary))
            .into_any_element(),
        ActivityRow::Plan {
            completed,
            total,
            failed,
            active_step,
        } => {
            let fg = if failed > 0 {
                tokens.danger
            } else if completed == total && total > 0 {
                tokens.success
            } else {
                tokens.text_secondary
            };
            let noun = if total == 1 { "step" } else { "steps" };
            let count_text = if failed > 0 {
                format!("{completed} of {total} {noun} · {failed} failed")
            } else {
                format!("{completed} of {total} {noun}")
            };
            div()
                .id(("activity-plan", idx))
                .cursor_pointer()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px(px(space::SM))
                .py(px(space::SM))
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .tooltip(text_tooltip("Toggle structured plan details", tokens))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.dispatch_activity_action(ActivityAction::TogglePlan, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(space::SM))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(space::SM))
                                .child(lucide_icon(Icon::FileText, 13.0, tokens.text_secondary))
                                .child(
                                    div()
                                        .text_size(px(font_size::TRIGGER))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child("Plan"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(space::XS))
                                .flex_shrink_0()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(fg))
                                .child(count_text)
                                .child(lucide_icon(
                                    Icon::ChevronRight,
                                    12.0,
                                    tokens.text_secondary,
                                )),
                        ),
                )
                .when_some(active_step, |el, step| {
                    el.child(
                        div()
                            .pl(px(21.0))
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .truncate()
                            .child(sanitize_single_line(&step)),
                    )
                })
                .into_any_element()
        }
        ActivityRow::Subagent {
            agent_id,
            session_id,
            label,
            backend,
            status,
            can_cancel,
        } => {
            let fg = match status {
                SubagentStatus::Running => tokens.accent_text,
                SubagentStatus::Completed => tokens.success,
                SubagentStatus::Failed => tokens.danger,
                SubagentStatus::Cancelled => tokens.text_secondary,
            };
            let target_id = agent_id.clone();
            let cancel_sid = session_id;
            let cancel_aid = agent_id.clone();
            div()
                .id(("activity-agent", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .py(px(space::SM))
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .tooltip(text_tooltip(
                    format!("{} ({backend})", sanitize_single_line(&label)),
                    tokens,
                ))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.dispatch_activity_action(ActivityAction::FocusAgent(target_id.clone()), cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(space::XS))
                                .min_w_0()
                                .child(lucide_icon(Icon::Bot, 13.0, fg))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(middle_elide(&sanitize_single_line(&label), 28)),
                                ),
                        )
                        .child(
                            div()
                                .pl(px(17.0))
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(format!("{backend} · {}", subagent_status_label(status))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .flex_shrink_0()
                        .when(can_cancel, |el| {
                            el.child(
                                div()
                                    .id(("activity-agent-stop", idx))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .tooltip(text_tooltip("Stop subagent", tokens))
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        app.dispatch_activity_action(
                                            ActivityAction::CancelAgent {
                                                session_id: cancel_sid.clone(),
                                                agent_id: cancel_aid.clone(),
                                            },
                                            cx,
                                        );
                                    }))
                                    .child("Stop"),
                            )
                        })
                        .child(lucide_icon(Icon::ChevronRight, 12.0, tokens.text_secondary)),
                )
                .into_any_element()
        }
        ActivityRow::BackgroundTask {
            task_id,
            session_id,
            label,
            backend,
            status,
            error,
            can_cancel,
        } => {
            let fg = match status {
                TaskStatus::Parked => tokens.warning,
                TaskStatus::Failed => tokens.danger,
                TaskStatus::Running => tokens.accent_text,
                TaskStatus::Done => tokens.success,
                TaskStatus::Queued | TaskStatus::Cancelled => tokens.text_secondary,
            };
            let icon = match status {
                TaskStatus::Parked => Icon::ShieldExclamationPoint,
                TaskStatus::Failed => Icon::TriangleExclamationPoint,
                TaskStatus::Done => Icon::Check,
                TaskStatus::Cancelled => Icon::X,
                TaskStatus::Running | TaskStatus::Queued => Icon::Activity,
            };
            let open_sid = session_id.clone();
            let cancel_tid = task_id;
            div()
                .id(("activity-bg-task", idx))
                .when(open_sid.is_some(), |el| {
                    let sid = open_sid.clone().unwrap_or_default();
                    el.cursor_pointer()
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.dispatch_activity_action(
                                ActivityAction::OpenTaskSession(sid.clone()),
                                cx,
                            );
                        }))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .py(px(space::SM))
                .rounded(px(radius::ROW))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(space::XS))
                                .min_w_0()
                                .child(lucide_icon(icon, 12.5, fg))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(middle_elide(&sanitize_single_line(&label), 28)),
                                ),
                        )
                        .child(
                            div()
                                .pl(px(16.0))
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(fg))
                                .truncate()
                                .child(match error {
                                    Some(ref err) if status == TaskStatus::Failed => format!(
                                        "{backend} · {} — {}",
                                        task_status_label(status),
                                        sanitize_single_line(err)
                                    ),
                                    _ => format!("{backend} · {}", task_status_label(status)),
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .flex_shrink_0()
                        .when(can_cancel, |el| {
                            el.child(
                                div()
                                    .id(("activity-task-cancel", idx))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .tooltip(text_tooltip("Cancel background task", tokens))
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        app.dispatch_activity_action(
                                            ActivityAction::CancelTask(cancel_tid.clone()),
                                            cx,
                                        );
                                    }))
                                    .child("Cancel"),
                            )
                        })
                        .when(open_sid.is_some(), |el| {
                            el.child(lucide_icon(Icon::ChevronRight, 12.0, tokens.text_secondary))
                        }),
                )
                .into_any_element()
        }
        ActivityRow::Tasks {
            completed,
            total,
            failed,
        } => {
            let fg = if failed > 0 {
                tokens.danger
            } else {
                tokens.text_secondary
            };
            let right_text = if failed > 0 {
                format!("{completed} of {total} · {failed} failed")
            } else {
                format!("{completed} of {total}")
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .py(px(space::SM))
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Tasks"),
                )
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(fg))
                        .child(right_text),
                )
                .into_any_element()
        }
        ActivityRow::Verification {
            label,
            detail,
            failed,
        } => {
            let fg = if failed {
                tokens.danger
            } else {
                tokens.success
            };
            let icon = if failed {
                Icon::TriangleExclamationPoint
            } else {
                Icon::Check
            };
            div()
                .id(("activity-verification", idx))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .py(px(space::SM))
                .tooltip(text_tooltip(sanitize_single_line(&detail), tokens))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .min_w_0()
                        .child(lucide_icon(icon, 12.5, fg))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(sanitize_single_line(&label)),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(140.0))
                        .truncate()
                        .text_size(px(font_size::CAPTION))
                        .text_color(ThemeTokens::color(fg))
                        .child(sanitize_single_line(&detail)),
                )
                .into_any_element()
        }
        ActivityRow::ContextAndUsage {
            context_percent,
            estimated_cost_label,
            tokens_summary,
        } => {
            let left_label = match (context_percent, tokens_summary) {
                (Some(pct), _) => format!("Context {pct}%"),
                (None, Some(tok)) => tok,
                (None, None) => String::new(),
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::SM))
                .pt(px(space::SM))
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .text_size(px(font_size::CAPTION))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(left_label)
                .when_some(estimated_cost_label, |el, cost| el.child(cost))
                .into_any_element()
        }
    }
}
