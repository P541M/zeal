//! Full-screen scrollable permission review modal for `zeal-gui`.
//!
//! Ensures users can inspect the complete command, arguments, target paths, and
//! approval scope before enabling one-time or session-wide approval. Denial
//! remains available at every window size and scroll position.

use crate::icons::{Icon, lucide_icon};
use crate::state::wrapped_permission_lines;
use crate::theme::{ThemeTokens, radius};
use crate::views::ZealGuiApp;
use gpui::{
    Context, FontWeight, IntoElement, MouseButton, ParentElement, Styled, div, prelude::*, px,
};
use zeal_protocol::PermissionScope;
use zeal_protocol::permission::build_permission_view;

pub(crate) fn render_permission_modal(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    if !app.state.permission_review_open {
        return None;
    }
    let approval = app.state.active_pending_approval()?;
    let queue_len = app.state.pending_approvals.len();
    let selected_idx = app.state.selected_approval;
    let mono_family = app.state.appearance.mono_font_family();

    let view = build_permission_view(
        &approval.tool_name,
        &approval.summary,
        &approval.detail,
        approval.details.as_ref(),
    );
    let cols = app.state.last_permission_modal_cols.max(1);
    let wrapped_lines = wrapped_permission_lines(approval, cols);

    let can_once = app
        .state
        .can_approve_pending(&approval.request_id, PermissionScope::Once);
    let allows_session = approval.allows_session();
    let can_session = app
        .state
        .can_approve_pending(&approval.request_id, PermissionScope::Session);

    let req_once = approval.request_id.clone();
    let req_session = approval.request_id.clone();
    let req_deny = approval.request_id.clone();

    let status_text = if can_once {
        "Full request reviewed — approval enabled"
    } else {
        "Scroll to the bottom to review the full request before approving"
    };

    Some(
        div()
            .id("perm-review-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(ThemeTokens::color(tokens.modal_backdrop))
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _ev, _w, cx| {
                    app.close_permission_review(cx);
                }),
            )
            .child(
                div()
                    .id("perm-review-dialog")
                    .w_full()
                    .max_w(px(720.0))
                    .h_full()
                    .max_h(px(640.0))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .rounded(px(radius::MODAL))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_subtle))
                    .bg(ThemeTokens::color(tokens.surface_raised))
                    .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    // Header
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(ThemeTokens::color(tokens.border_hairline))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(lucide_icon(Icon::Shield, 15.0, tokens.accent_text))
                                    .when_some(view.mcp_badge.clone(), |el, badge| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ThemeTokens::color(tokens.accent_text))
                                                .child(badge),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .truncate()
                                            .child(format!(
                                                "Permission review: {}",
                                                view.tool_label
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .when(queue_len > 1, |el| {
                                        el.child(
                                            div()
                                                .id("perm-modal-prev")
                                                .cursor_pointer()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(px(radius::CONTROL))
                                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                                .text_xs()
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .child("<")
                                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                                    app.state.select_prev_approval();
                                                    app.permission_scroll
                                                        .set_offset(gpui::point(px(0.0), px(0.0)));
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child(format!(
                                                    "{} of {queue_len}",
                                                    selected_idx + 1
                                                )),
                                        )
                                        .child(
                                            div()
                                                .id("perm-modal-next")
                                                .cursor_pointer()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(px(radius::CONTROL))
                                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                                .text_xs()
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .child(">")
                                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                                    app.state.select_next_approval();
                                                    app.permission_scroll
                                                        .set_offset(gpui::point(px(0.0), px(0.0)));
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("perm-modal-close")
                                            .cursor_pointer()
                                            .px_2()
                                            .py_1()
                                            .rounded(px(radius::CONTROL))
                                            .bg(ThemeTokens::color(tokens.surface_subtle))
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child("Close (Esc)")
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                app.close_permission_review(cx);
                                            })),
                                    ),
                            ),
                    )
                    // Scrollable body
                    .child(
                        div()
                            .id("perm-review-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&app.permission_scroll)
                            .on_scroll_wheel(cx.listener(|_app, _ev, _w, cx| {
                                cx.notify();
                            }))
                            .px_4()
                            .py_3()
                            .flex()
                            .flex_col()
                            .gap_2()
                            // Full untruncated tool & MCP server identity inside the scrollable body
                            .child(
                                div()
                                    .font_family(mono_family)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens.accent_text))
                                    .child(match &view.mcp_badge {
                                        Some(badge) => format!("{badge} {}", view.tool_label),
                                        None => view.tool_label.clone(),
                                    }),
                            )
                            // Summary
                            .children(view.summary_lines.iter().filter(|l| !l.is_empty()).map(
                                |line| {
                                    div()
                                        .text_sm()
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(line.clone())
                                },
                            ))
                            // Elevated risk warning
                            .when_some(view.warning.clone(), |el, warning| {
                                el.child(
                                    div()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded(px(radius::CONTROL))
                                        .bg(ThemeTokens::color(tokens.surface_subtle))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ThemeTokens::color(tokens.danger))
                                        .child(warning),
                                )
                            })
                            // Scope explanation
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .children(view.scope_lines.iter().map(|line| {
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(line.clone())
                                    })),
                            )
                            // Full wrapped details
                            .when(!wrapped_lines.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p_2p5()
                                        .rounded(px(radius::CONTROL))
                                        .bg(ThemeTokens::color(tokens.bg_code))
                                        .font_family(mono_family)
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .flex()
                                        .flex_col()
                                        .children(wrapped_lines.into_iter().map(|line| {
                                            div().min_w_0().child(if line.is_empty() {
                                                " ".to_string()
                                            } else {
                                                line
                                            })
                                        })),
                                )
                            }),
                    )
                    // Pinned footer with review status and actions
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(ThemeTokens::color(tokens.border_hairline))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(if can_once {
                                        tokens.text_secondary
                                    } else {
                                        tokens.accent_text
                                    }))
                                    .child(status_text),
                            )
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
                                            .gap_2()
                                            .child(
                                                div()
                                                    .id("perm-modal-allow-once")
                                                    .px_3()
                                                    .py_1p5()
                                                    .rounded(px(radius::CONTROL))
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .when(can_once, |btn| {
                                                        btn.cursor_pointer()
                                                            .bg(ThemeTokens::color(tokens.accent))
                                                            .text_color(ThemeTokens::color(
                                                                tokens.bg_canvas,
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |app, _ev, _w, cx| {
                                                                    app.approve_pending_permission(
                                                                        &req_once,
                                                                        PermissionScope::Once,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                    })
                                                    .when(!can_once, |btn| {
                                                        btn.bg(ThemeTokens::color(
                                                            tokens.surface_subtle,
                                                        ))
                                                        .text_color(ThemeTokens::color(
                                                            tokens.text_muted,
                                                        ))
                                                    })
                                                    .child("Allow once"),
                                            )
                                            .when(allows_session, |row| {
                                                row.child(
                                                    div()
                                                        .id("perm-modal-allow-session")
                                                        .px_3()
                                                        .py_1p5()
                                                        .rounded(px(radius::CONTROL))
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .when(can_session, |btn| {
                                                            btn.cursor_pointer()
                                                                .bg(ThemeTokens::color(
                                                                    tokens.surface_button_secondary,
                                                                ))
                                                                .text_color(ThemeTokens::color(
                                                                    tokens.text_primary,
                                                                ))
                                                                .on_click(cx.listener(
                                                                    move |app, _ev, _w, cx| {
                                                                        app.approve_pending_permission(
                                                                            &req_session,
                                                                            PermissionScope::Session,
                                                                            cx,
                                                                        );
                                                                    },
                                                                ))
                                                        })
                                                        .when(!can_session, |btn| {
                                                            btn.bg(ThemeTokens::color(
                                                                tokens.surface_subtle,
                                                            ))
                                                            .text_color(ThemeTokens::color(
                                                                tokens.text_muted,
                                                            ))
                                                        })
                                                        .child("Allow session"),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("perm-modal-deny")
                                            .cursor_pointer()
                                            .px_3()
                                            .py_1p5()
                                            .rounded(px(radius::CONTROL))
                                            .bg(ThemeTokens::color(tokens.danger))
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(tokens.bg_canvas))
                                            .child("Deny")
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                app.deny_pending_permission(&req_deny, cx);
                                            })),
                                    ),
                            ),
                    ),
            ),
    )
}
