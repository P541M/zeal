//! Centered ~720px streaming chat canvas with styled Markdown, auto-folding
//! tool activity groups, inline permission queue, and Workspace Trust banner.

use crate::actions::{
    KeyTarget, reveal_hidden_characters, sanitize_single_line, sanitize_untrusted_text,
};
use crate::activity_model::{
    backend_display_label, first_line_preview, plan_status_label, subagent_status_label,
    task_status_label,
};
use crate::icons::{Icon, lucide_icon};
use crate::markdown::{CellAlign, InlineSpan, MarkdownBlock, parse_streaming_markdown};
use crate::settings_model::SettingsSection;
use crate::state::{
    ChatBlock, MessageActionKind, ToolActivityGroup, WorkFold, WorkspaceTrustBanner,
    wrapped_permission_lines,
};
use crate::syntax::{SyntaxLang, highlight_code_block};
use crate::theme::{ThemeMode, ThemeTokens, font_size, radius, space};
use crate::transcript_rows::{RowsKey, TranscriptRows, disclosed};
use crate::views::{ZealGuiApp, composer, text_tooltip};
use crate::zeal_mark::ZealMark;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, FontStyle, FontWeight, HighlightStyle,
    InteractiveText, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    ScrollHandle, SharedString, Styled, StyledText, UnderlineStyle, Window, anchored, canvas,
    deferred, div, point, prelude::*, px, rems,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;
use zeal_protocol::permission::build_permission_view;
use zeal_protocol::recovery::reset_text;
use zeal_protocol::{
    BackendKind, ClientCommand, PermissionScope, PlanEntryStatus, PullChecksState,
    PullLookupOutcome, PullRecord, PullState, PullSuggestion, SubagentStatus, SubagentSummary,
    TaskIsolation, TaskStatus, TaskSummary, TurnFailureKind, WorkspaceRef,
};

const CHAT_COLUMN_MAX_WIDTH: f32 = 720.0;
const CHAT_GUTTER: f32 = 24.0;
const CHAT_MD_ID: &str = "chat-md-code";
const USER_BUBBLE_MAX_WIDTH: f32 = 560.0;
// chat-scroll uses px_6() (24px * 2 = 48px) + center pane border_1() (2px).
const CHAT_HORIZONTAL_INSET: f32 = 50.0;

pub(crate) fn user_bubble_max_width(conversation_w: f32) -> f32 {
    if !conversation_w.is_finite() || conversation_w <= 0.0 {
        return USER_BUBBLE_MAX_WIDTH;
    }
    let transcript_w = (conversation_w - CHAT_HORIZONTAL_INSET).clamp(0.0, CHAT_COLUMN_MAX_WIDTH);
    transcript_w.min(USER_BUBBLE_MAX_WIDTH)
}

pub(crate) fn render_chat_canvas(
    app: &ZealGuiApp,
    conversation_w: f32,
    conversation_h: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let compact = app.state.appearance.density.is_compact();
    let mono_family = app.state.appearance.mono_font_family();
    let bubble_max_w = user_bubble_max_width(conversation_w);
    let row_gap = if compact { 8.0 } else { 16.0 };

    let mut column = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(row_gap))
        .py(px(if compact { 12.0 } else { 24.0 }));

    if app.state.replaying && app.state.blocks.is_empty() && app.state.disconnected.is_none() {
        column = column.child(super::Loading::new(
            "Restoring session…",
            32.,
            tokens,
            app.state.appearance.reduced_motion,
        ));
    }
    if let Some(banner) = app
        .state
        .trust_banner
        .as_ref()
        .filter(|b| b.is_restricted())
    {
        column = column.child(render_trust_banner(app, banner, tokens, cx));
    }

    if let Some(msg) = app
        .state
        .pull_discovery_outcome
        .as_ref()
        .and_then(pull_outcome_message)
    {
        column = column.child(render_pull_notice(msg, tokens));
    }

    if let Some(task) = app.state.linked_session_task() {
        column = column.child(render_linked_task_strip(app, task, tokens, cx));
    }

    let mut placed = vec![false; app.state.pulls.len()];
    let first_block_seq = app.state.block_seqs.first().copied().unwrap_or(u64::MAX);
    for (p_idx, rec) in app.state.pulls.iter().enumerate() {
        if rec.link.first_seq < first_block_seq || rec.link.first_seq == 0 {
            placed[p_idx] = true;
            column = column.child(render_pull_card(
                p_idx,
                rec,
                mono_family,
                app.state.privacy_mode(),
                tokens,
                cx,
            ));
        }
    }

    let now = Instant::now();
    let conversation_focused = app.state.key_target() == KeyTarget::Conversation;
    let live_thinking = app.state.live_thinking_block();
    let folds = app.state.work_folds();
    let fold_of: HashMap<usize, &WorkFold> = folds
        .iter()
        .flat_map(|fold| {
            fold.blocks
                .iter()
                .chain([&fold.answer])
                .map(move |&idx| (idx, fold))
        })
        .collect();
    let compact_tools = app
        .state
        .settings
        .parsed_config
        .desktop
        .compact_tool_summaries;
    app.transcript_rows.borrow_mut().begin_frame(
        RowsKey {
            session: app.state.active_session_id.clone(),
            width: (conversation_w - CHAT_HORIZONTAL_INSET).clamp(0.0, CHAT_COLUMN_MAX_WIDTH),
            appearance: app.state.appearance.clone(),
            compact_tools,
            disclosed: disclosed(&app.state.blocks, &folds),
        },
        app.state.blocks.len(),
    );
    // Only rows within a screen of the view are drawn.
    // shortcut: the first frame after a switch, resize, font change or a row that opens or
    // closes draws every row, use gpui::list if that hitch matters
    let view_h = f32::from(app.chat_scroll.bounds().size.height);
    let scroll_y = if app.state.chat_scroll_state.pinned_to_bottom
        && app.state.pending_source_reveal_seq.is_none()
    {
        f32::from(app.chat_scroll.max_offset().height)
    } else {
        -f32::from(app.chat_scroll.offset().y)
    };
    let mut far: Vec<usize> = Vec::new();
    for (idx, block) in app.state.blocks.iter().enumerate() {
        let this_seq = app.state.block_seqs.get(idx).copied().unwrap_or(0);
        let menu_open = app
            .state
            .message_menu
            .as_ref()
            .is_some_and(|(s, _)| *s == this_seq);
        let is_copied = app.state.is_message_copied(idx, this_seq);
        let focused_action = app
            .state
            .focused_message_action
            .filter(|f| f.block_idx == idx)
            .map(|f| f.action);
        let copy_focused = focused_action == Some(MessageActionKind::Copy);
        let side_focused = focused_action == Some(MessageActionKind::OpenInSideChat);
        let row_visible = menu_open || is_copied || focused_action.is_some();
        let needs_reveal = this_seq != 0 && app.state.pending_source_reveal_seq == Some(this_seq);
        let highlight_alpha = if this_seq != 0 {
            app.state.source_highlight_opacity(this_seq, now)
        } else {
            None
        };
        let is_focused_target = this_seq != 0
            && conversation_focused
            && app.state.focused_message_seq == Some(this_seq);
        let reveal_scroll = needs_reveal.then(|| app.chat_scroll.clone());
        let fold = fold_of.get(&idx).copied();
        let is_answer = fold.is_some_and(|fold| fold.answer == idx);
        let hidden = fold.is_some_and(|fold| !fold.expanded) && !is_answer;
        let timed_above = folds.iter().any(|fold| fold.summary == idx);
        let summary_below = inline_summary(&app.state.blocks, idx).is_some();
        // A row that draws nothing takes no height, however it was measured before.
        let absent = hidden
            || match block {
                ChatBlock::Assistant {
                    thinking,
                    markdown,
                    streaming,
                    ..
                } => {
                    let thinking = if is_answer { "" } else { thinking.as_str() };
                    is_empty_assistant_block(thinking, markdown, *streaming) && !menu_open
                }
                ChatBlock::TurnSummary(block) => {
                    (idx > 0 && inline_summary(&app.state.blocks, idx - 1).is_some())
                        || paired_stopped_recovery_for_summary(&app.state.blocks, idx, block)
                            .is_some()
                }
                _ => false,
            };
        // What else can change a row's height while it is out of view.
        let shape = u8::from(is_answer) | u8::from(timed_above) << 1 | u8::from(summary_below) << 2;
        if fold.is_some_and(|fold| fold.blocks.first() == Some(&idx) || is_answer) {
            column = push_spacer(column, &mut far, app, row_gap);
        }
        if let Some(fold) = fold.filter(|fold| fold.blocks.first() == Some(&idx)) {
            column = column.child(render_work_row(app, fold, tokens, cx));
        }
        if let Some(fold) = fold.filter(|_| is_answer) {
            // The answer's own reasoning is part of the work, above the line.
            if let ChatBlock::Assistant {
                thinking,
                thinking_expanded,
                ..
            } = block
                && fold.expanded
                && !thinking.trim().is_empty()
            {
                column = column.child(render_assistant_block(
                    idx,
                    thinking,
                    *thinking_expanded,
                    "",
                    false,
                    None,
                    app.state.thinking_durations.get(&this_seq).copied(),
                    &app.state.appearance,
                    tokens,
                    LinkUi::new(app, None, cx),
                    cx,
                ));
            }
            column = column.child(
                div()
                    .w_full()
                    .h(px(1.0))
                    .flex_shrink_0()
                    .mt(px(if compact { -4.0 } else { -8.0 }))
                    .bg(ThemeTokens::color(tokens.border_hairline)),
            );
        }
        let is_far = !absent
            && idx + 1 < app.state.blocks.len()
            && !row_visible
            && !menu_open
            && !is_focused_target
            && !needs_reveal
            && highlight_alpha.is_none()
            && app
                .pinned_link
                .as_ref()
                .is_none_or(|link| link.message.1 != idx as u64)
            && app
                .transcript_rows
                .borrow()
                .is_far(idx, this_seq, shape, scroll_y, view_h);
        let element: Option<gpui::AnyElement> = match block {
            _ if absent || is_far => None,
            ChatBlock::User(text) => {
                let msg_text = text.clone();
                let menu_text = text.clone();
                let show_actions = !text.is_empty();
                Some(
                    div()
                        .id(("chat-msg-user", idx))
                        .relative()
                        .group(format!("msg-grp-{idx}"))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(highlight_alpha.is_some() || is_focused_target, |el| {
                            el.child(render_source_highlight_overlay(
                                highlight_alpha,
                                is_focused_target,
                                app.state.appearance.reduced_motion,
                                tokens,
                            ))
                        })
                        .when_some(reveal_scroll, |el, scroll| {
                            el.child(render_source_reveal_canvas(this_seq, scroll, cx))
                        })
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.state.message_menu = Some((this_seq, msg_text.clone()));
                                cx.notify();
                            }),
                        )
                        .child(render_user_bubble(text, bubble_max_w, tokens))
                        .when(app.state.queued_messages.contains(this_seq), |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_end()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(lucide_icon(Icon::Clock, 11.0, tokens.text_secondary))
                                    .child("Waits for the current turn"),
                            )
                        })
                        .when(show_actions, |el| {
                            el.child(div().w_full().flex().justify_end().child(
                                render_message_action_row(
                                    idx,
                                    this_seq,
                                    menu_text,
                                    row_visible,
                                    is_copied,
                                    copy_focused,
                                    side_focused,
                                    tokens,
                                    cx,
                                ),
                            ))
                        })
                        .when(menu_open, |el| {
                            el.child(render_message_actions_popover(
                                idx,
                                this_seq,
                                text.clone(),
                                tokens,
                                cx,
                            ))
                        })
                        .into_any_element(),
                )
            }
            ChatBlock::Assistant {
                thinking,
                thinking_expanded,
                markdown,
                streaming,
            } => {
                let thinking = if is_answer { "" } else { thinking.as_str() };
                {
                    let msg_text = markdown.clone();
                    let menu_text = markdown.clone();
                    Some(
                        div()
                            .id(("chat-msg-assistant", idx))
                            .relative()
                            .group(format!("msg-grp-{idx}"))
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .when(highlight_alpha.is_some() || is_focused_target, |el| {
                                el.child(render_source_highlight_overlay(
                                    highlight_alpha,
                                    is_focused_target,
                                    app.state.appearance.reduced_motion,
                                    tokens,
                                ))
                            })
                            .when_some(reveal_scroll, |el, scroll| {
                                el.child(render_source_reveal_canvas(this_seq, scroll, cx))
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    app.state.message_menu = Some((this_seq, msg_text.clone()));
                                    cx.notify();
                                }),
                            )
                            .child(render_assistant_block(
                                idx,
                                if live_thinking == Some(idx) {
                                    app.state.shown_reply(idx, thinking)
                                } else {
                                    thinking
                                },
                                *thinking_expanded,
                                if app.state.thinking_started_at.is_some() {
                                    markdown
                                } else {
                                    app.state.shown_reply(idx, markdown)
                                },
                                live_thinking == Some(idx),
                                app.state.thinking_started_at,
                                app.state.thinking_durations.get(&this_seq).copied(),
                                &app.state.appearance,
                                tokens,
                                LinkUi::new(app, focused_action, cx),
                                cx,
                            ))
                            .when_some(inline_summary(&app.state.blocks, idx), |el, summary| {
                                el.child(render_turn_summary(
                                    app,
                                    idx + 1,
                                    summary,
                                    false,
                                    is_answer,
                                    mono_family,
                                    tokens,
                                    cx,
                                ))
                            })
                            .when(!*streaming && !markdown.trim().is_empty(), |el| {
                                el.child(render_message_action_row(
                                    idx,
                                    this_seq,
                                    menu_text,
                                    row_visible,
                                    is_copied,
                                    copy_focused,
                                    side_focused,
                                    tokens,
                                    cx,
                                ))
                            })
                            .when(menu_open, |el| {
                                el.child(render_message_actions_popover(
                                    idx,
                                    this_seq,
                                    markdown.clone(),
                                    tokens,
                                    cx,
                                ))
                            })
                            .into_any_element(),
                    )
                }
            }
            ChatBlock::ToolGroup(group) => Some(
                render_tool_group(
                    idx,
                    group,
                    app.state
                        .settings
                        .parsed_config
                        .desktop
                        .compact_tool_summaries,
                    app.state.appearance.reduced_motion,
                    mono_family,
                    tokens,
                    cx,
                )
                .into_any_element(),
            ),
            ChatBlock::SubagentCard { agent_id, expanded } => Some(
                if let Some(agent) = app.state.active_session_subagent(agent_id) {
                    render_subagent_card(idx, agent, *expanded, mono_family, tokens, cx)
                        .into_any_element()
                } else {
                    div().into_any_element()
                },
            ),
            ChatBlock::TurnSummary(block) => {
                if block.summary.outcome == zeal_protocol::TurnOutcome::Cancelled {
                    Some(
                        render_stopped_turn_row(
                            app,
                            idx,
                            Some((idx, block.as_ref())),
                            None,
                            false,
                            mono_family,
                            tokens,
                            cx,
                        )
                        .into_any_element(),
                    )
                } else {
                    let explained =
                        matches!(app.state.blocks.get(idx + 1), Some(ChatBlock::Recovery(_)));
                    Some(
                        render_turn_summary(
                            app,
                            idx,
                            block,
                            explained,
                            timed_above,
                            mono_family,
                            tokens,
                            cx,
                        )
                        .into_any_element(),
                    )
                }
            }
            ChatBlock::Recovery(block) => {
                let can_act = app
                    .state
                    .actionable_recovery()
                    .is_some_and(|latest| std::ptr::eq(latest, block.as_ref()));
                if block.kind == zeal_protocol::TurnFailureKind::Interrupted {
                    let paired =
                        paired_stopped_summary_for_recovery(&app.state.blocks, idx, block.turn_seq)
                            .map(|summary| (idx - 1, summary));
                    Some(
                        render_stopped_turn_row(
                            app,
                            idx,
                            paired,
                            Some(block.as_ref()),
                            can_act,
                            mono_family,
                            tokens,
                            cx,
                        )
                        .into_any_element(),
                    )
                } else {
                    Some(
                        render_recovery(idx, block, can_act, app.state.active_backend, tokens, cx)
                            .into_any_element(),
                    )
                }
            }
            ChatBlock::SystemNotice(notice) => Some(
                div()
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(notice.clone())
                    .into_any_element(),
            ),
            ChatBlock::HandoffDivider { from, to, reason } => Some(
                div()
                    .flex()
                    .justify_center()
                    .gap_2()
                    .py_2()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2p5()
                            .py_0p5()
                            .rounded_md()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .child(format!("Handoff: {}", from.as_str()))
                            .child(lucide_icon(Icon::ArrowRight, 12.0, tokens.text_muted))
                            .child(format!("{} ({reason})", to.as_str())),
                    )
                    .into_any_element(),
            ),
        };
        if is_far {
            far.push(idx);
        } else if let Some(el) = element {
            column = push_spacer(column, &mut far, app, row_gap);
            column = column.child(render_measured_row(app, idx, this_seq, shape, el));
        } else {
            app.transcript_rows.borrow_mut().forget(idx);
        }

        let this_seq = app.state.block_seqs.get(idx).copied().unwrap_or(0);
        let next_seq = app
            .state
            .block_seqs
            .get(idx + 1)
            .copied()
            .unwrap_or(u64::MAX);
        for (p_idx, rec) in app.state.pulls.iter().enumerate() {
            if !placed[p_idx] && rec.link.first_seq >= this_seq && rec.link.first_seq < next_seq {
                placed[p_idx] = true;
                column = push_spacer(column, &mut far, app, row_gap);
                column = column.child(render_pull_card(
                    p_idx,
                    rec,
                    mono_family,
                    app.state.privacy_mode(),
                    tokens,
                    cx,
                ));
            }
        }
    }

    column = push_spacer(column, &mut far, app, row_gap);

    for (p_idx, rec) in app.state.pulls.iter().enumerate() {
        if !placed[p_idx] {
            column = column.child(render_pull_card(
                p_idx,
                rec,
                mono_family,
                app.state.privacy_mode(),
                tokens,
                cx,
            ));
        }
    }

    for (s_idx, suggestion) in app.state.pull_suggestions.iter().enumerate() {
        column = column.child(render_pull_suggestion(
            s_idx,
            suggestion,
            mono_family,
            app.state.privacy_mode(),
            tokens,
            cx,
        ));
    }

    if app.state.streaming && app.state.is_cancelling() {
        column = column.child(
            div()
                .id("turn-stopping-cue")
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    ZealMark::rest(21.0)
                        .foreground(tokens)
                        .reduced_motion(app.state.appearance.reduced_motion),
                )
                .child("Stopping…"),
        );
    } else if app.state.waiting_for_first_event() {
        let elapsed = app.state.turn_started_at.map(|t| t.elapsed());
        let show_breathe = elapsed.is_some_and(|d| d.as_millis() >= 180);
        let elapsed_secs = elapsed.map(|d| d.as_secs());
        let show_timer =
            !app.state.appearance.reduced_motion && elapsed_secs.is_some_and(|secs| secs >= 2);
        column = column.child(
            div()
                .id("turn-waiting-cue")
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    ZealMark::breathe_when(show_breathe, app.state.turn_started_at)
                        .size_px(21.0)
                        .foreground(tokens)
                        .reduced_motion(app.state.appearance.reduced_motion),
                )
                .child("Waiting for response…")
                .when(show_timer, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_family)
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!("{}s", elapsed_secs.unwrap_or(0))),
                    )
                }),
        );
    }

    let active_approval = app.state.active_pending_approval();
    let starter_actions = if app.state.is_launchpad() {
        super::launchpad::render_starter_actions(app, tokens, cx)
    } else {
        None
    };

    let composer_budget = composer::compute_composer_viewport(&composer::ComposerViewportInput {
        conversation_w,
        conversation_h,
        rem_size_px: app.state.appearance.rem_size_px(),
        compact,
        is_launchpad: app.state.is_launchpad(),
        has_launchpad_pills: starter_actions.is_some(),
        has_pending_approval: active_approval.is_some(),
        has_session_plan: !app.state.session_plan.is_empty(),
        has_provider_off_notice: app.state.provider_off_notice().is_some(),
        has_attachments: !app.state.attached_files.is_empty(),
    });
    let dock_progress = app.main_composer_dock_progress.clamp(0.0, 1.0);
    let top_flex_grow = 1.0 + dock_progress;
    let bottom_flex_grow = (1.0 - dock_progress).max(0.0);
    let quiet_launchpad = app.state.is_launchpad() && !app.state.replaying;

    if !quiet_launchpad
        && app.state.chat_scroll_state.pinned_to_bottom
        && app.state.pending_source_reveal_seq.is_none()
    {
        app.chat_scroll.scroll_to_bottom();
    }

    let mut top_region = div()
        .relative()
        .flex_basis(px(0.0))
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col();
    top_region.style().flex_grow = Some(top_flex_grow);

    if !quiet_launchpad {
        top_region = top_region
            .child(
                div()
                    .id("chat-scroll")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&app.chat_scroll)
                    .on_scroll_wheel(cx.listener(|app, ev: &gpui::ScrollWheelEvent, w, cx| {
                        let off = app.chat_scroll.offset();
                        let max = app.chat_scroll.max_offset();
                        let delta_y = f32::from(ev.delta.pixel_delta(w.line_height()).y);
                        app.state.chat_scroll_state.apply_wheel_scroll(
                            f32::from(off.y),
                            f32::from(max.height),
                            delta_y,
                        );
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, _ev, _w, cx| {
                            app.state.focus_conversation();
                            cx.notify();
                        }),
                    )
                    .child(
                        // The width cap sits here, not on the column. Text under a capped child is
                        // measured at the uncapped width, so auto-scroll stops short of the end.
                        // A row here overestimates the height instead and scrolls into blank space.
                        div()
                            .w_full()
                            .min_w_0()
                            .max_w(px(CHAT_COLUMN_MAX_WIDTH + 2.0 * CHAT_GUTTER))
                            .mx_auto()
                            .px(px(CHAT_GUTTER))
                            .child(column),
                    ),
            )
            .when(app.state.chat_scroll_state.unseen_while_scrolled, |el| {
                el.child(
                    div()
                        .id("jump-to-latest")
                        .cursor_pointer()
                        .absolute()
                        .bottom_3()
                        .right_6()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_hairline))
                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.chat_scroll_state.pin_to_bottom();
                            app.chat_scroll.scroll_to_bottom();
                            cx.notify();
                        }))
                        .child("Jump to latest"),
                )
            });
    }

    let mut root = div()
        .size_full()
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .child(top_region)
        // Pinned permission card slot between chat transcript and composer so decisions
        // and Deny remain visible regardless of transcript scroll position or window height.
        .when_some(active_approval, |el, approval| {
            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .flex()
                    .justify_center()
                    .px_6()
                    .pt_2()
                    .child(div().w_full().max_w(px(720.0)).min_w_0().child(
                        render_permission_card(
                            app,
                            approval,
                            app.state.pending_approvals.len(),
                            app.state.selected_approval,
                            mono_family,
                            tokens,
                            cx,
                        ),
                    )),
            )
        })
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .px_6()
                .pb_4()
                .pt_2()
                .gap_2()
                .when(!app.state.session_plan.is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .max_w(px(720.0))
                            .min_w_0()
                            .child(render_structured_plan_strip(app, tokens, cx)),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .max_w(px(720.0))
                        .min_w_0()
                        .flex_shrink_0()
                        .child(composer::render_composer(
                            app,
                            composer_budget,
                            dock_progress,
                            tokens,
                            cx,
                        )),
                ),
        );

    if bottom_flex_grow > 0.001 {
        let mut bottom_spacer = div()
            .w_full()
            .min_w_0()
            .min_h_0()
            .flex_basis(px(0.0))
            .flex()
            .flex_col()
            .items_center()
            .px_6()
            .when_some(starter_actions, |el, actions| el.child(actions));
        bottom_spacer.style().flex_grow = Some(bottom_flex_grow);
        root = root.child(bottom_spacer);
    }

    root
}

/// Computes the new `ScrollHandle` vertical offset (`y <= 0.0`) that brings
/// a target block into view inside the transcript viewport without jumping past
/// either end.
pub(crate) fn compute_reveal_scroll_offset(
    current_y: f32,
    max_offset_height: f32,
    viewport_top: f32,
    viewport_height: f32,
    target_top: f32,
    target_height: f32,
) -> f32 {
    let max_scroll = max_offset_height.max(0.0);
    if max_scroll <= 0.0 || viewport_height <= 0.0 {
        return 0.0;
    }
    let margin = (viewport_height * 0.18).clamp(16.0, 96.0);
    // For tall messages, align the top edge near the top of the viewport so the
    // start of the quoted message is always visible.
    let desired_top = if target_height >= viewport_height * 0.6 {
        viewport_top + margin.min(32.0)
    } else {
        let centered_top = viewport_top + (viewport_height - target_height) * 0.5;
        centered_top.min(viewport_top + margin)
    };
    let delta = target_top - desired_top;
    (current_y - delta).clamp(-max_scroll, 0.0)
}

fn render_source_highlight_overlay(
    highlight_alpha: Option<f32>,
    is_focused_target: bool,
    reduced_motion: bool,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let (bg_alpha, border_alpha) = if let Some(alpha) = highlight_alpha {
        if reduced_motion {
            (0.06_f32, 0.30_f32)
        } else {
            (0.09 * alpha, 0.40 * alpha)
        }
    } else if is_focused_target {
        (0.025, 0.22)
    } else {
        (0.0, 0.0)
    };
    let mut bg_color = ThemeTokens::color(tokens.accent);
    bg_color.a = bg_alpha;
    let mut border_color = ThemeTokens::color(tokens.accent);
    border_color.a = border_alpha;
    div()
        .absolute()
        .top(px(-4.0))
        .bottom(px(-4.0))
        .left(px(-8.0))
        .right(px(-8.0))
        .rounded(px(radius::ROW))
        .bg(bg_color)
        .border_1()
        .border_color(border_color)
}

fn render_source_reveal_canvas(
    seq: u64,
    scroll: ScrollHandle,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let entity = cx.entity();
    canvas(
        move |bounds, _window, cx| {
            let vp_bounds = scroll.bounds();
            let vp_height = f32::from(vp_bounds.size.height);
            if vp_height <= 0.0 {
                return;
            }
            let current_offset = scroll.offset();
            let max_offset = scroll.max_offset();
            let new_y = compute_reveal_scroll_offset(
                f32::from(current_offset.y),
                f32::from(max_offset.height),
                f32::from(vp_bounds.origin.y),
                vp_height,
                f32::from(bounds.origin.y),
                f32::from(bounds.size.height),
            );
            let entity = entity.clone();
            let scroll = scroll.clone();
            cx.defer(move |cx| {
                entity.update(cx, |app, cx| {
                    if app.state.pending_source_reveal_seq == Some(seq) {
                        scroll.set_offset(gpui::point(current_offset.x, px(new_y)));
                        app.state.pending_source_reveal_seq = None;
                        app.state.chat_scroll_state.pinned_to_bottom = false;
                        cx.notify();
                    }
                });
            });
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Top of a transcript row within the scrolled content.
fn content_top(row_y: Pixels, scroll: &ScrollHandle) -> f32 {
    f32::from(row_y - scroll.bounds().origin.y - scroll.offset().y)
}

/// A drawn row, which remembers its height. It must not cap its own width, see `chat-scroll`.
fn render_measured_row(
    app: &ZealGuiApp,
    idx: usize,
    seq: u64,
    shape: u8,
    element: AnyElement,
) -> impl IntoElement {
    let rows: Rc<RefCell<TranscriptRows>> = app.transcript_rows.clone();
    let scroll = app.chat_scroll.clone();
    div().relative().w_full().min_w_0().child(element).child(
        canvas(
            move |bounds, _window, _cx| {
                rows.borrow_mut().measured(
                    idx,
                    seq,
                    shape,
                    content_top(bounds.origin.y, &scroll),
                    f32::from(bounds.size.height),
                );
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    )
}

/// Draws the rows in `far`, if any, as one spacer of their height and empties it.
fn push_spacer(column: Div, far: &mut Vec<usize>, app: &ZealGuiApp, gap: f32) -> Div {
    if far.is_empty() {
        return column;
    }
    let run = std::mem::take(far);
    let height = app.transcript_rows.borrow().run_height(&run, gap);
    let rows = app.transcript_rows.clone();
    let scroll = app.chat_scroll.clone();
    column.child(
        div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .h(px(height))
            .child(
                canvas(
                    move |bounds, window, _cx| {
                        let near = rows.borrow_mut().run_moved(
                            &run,
                            content_top(bounds.origin.y, &scroll),
                            gap,
                            -f32::from(scroll.offset().y),
                            f32::from(scroll.bounds().size.height),
                        );
                        if near {
                            window.request_animation_frame();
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
}

fn render_linked_task_strip(
    app: &ZealGuiApp,
    task: &TaskSummary,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let fg = match task.status {
        TaskStatus::Parked => tokens.warning,
        TaskStatus::Failed => tokens.danger,
        TaskStatus::Running => tokens.accent_text,
        TaskStatus::Done => tokens.success,
        TaskStatus::Queued | TaskStatus::Cancelled => tokens.text_secondary,
    };
    let icon = match task.status {
        TaskStatus::Parked => Icon::ShieldExclamationPoint,
        TaskStatus::Failed => Icon::TriangleExclamationPoint,
        TaskStatus::Done => Icon::Check,
        TaskStatus::Cancelled => Icon::X,
        TaskStatus::Running | TaskStatus::Queued => Icon::Activity,
    };
    let backend = task
        .backend
        .map(|b| backend_display_label(b, task.acp_agent.as_deref()))
        .unwrap_or_else(|| "auto".to_string());
    let checkout = match task.isolation {
        TaskIsolation::Worktree => "Worktree",
        TaskIsolation::Local => "Local",
    };
    let can_cancel = matches!(
        task.status,
        TaskStatus::Queued | TaskStatus::Running | TaskStatus::Parked
    );
    let task_id = task.id.clone();
    let has_worktree = task.worktree_id.is_some();
    let err_line = (task.status == TaskStatus::Failed)
        .then_some(task.error.as_deref())
        .flatten()
        .map(|err| app.state.shown(&sanitize_single_line(err)))
        .filter(|s| !s.is_empty());

    div()
        .id("linked-task-strip")
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .px(px(space::MD))
        .py(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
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
                        .min_w_0()
                        .child(lucide_icon(icon, 13.5, fg))
                        .child(
                            div()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(fg))
                                .child(task_status_label(task.status)),
                        )
                        .child(
                            div()
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .truncate()
                                .child(format!("Background task · {backend} · {checkout}")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .flex_shrink_0()
                        .when(has_worktree, |el| {
                            el.child(
                                div()
                                    .id("linked-task-review")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.select_right_tab(
                                            crate::right_pane::RightPaneTab::Diffs,
                                            cx,
                                        );
                                    }))
                                    .child("Review diff"),
                            )
                        })
                        .when(can_cancel, |el| {
                            el.child(
                                div()
                                    .id("linked-task-cancel")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.send(ClientCommand::CancelTask {
                                            task_id: task_id.clone(),
                                        });
                                        cx.notify();
                                    }))
                                    .child("Cancel"),
                            )
                        }),
                ),
        )
        .when_some(err_line, |el, err| {
            el.child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.danger))
                    .child(err),
            )
        })
}

fn render_subagent_card(
    idx: usize,
    agent: &SubagentSummary,
    expanded: bool,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let fg = match agent.status {
        SubagentStatus::Running => tokens.accent_text,
        SubagentStatus::Completed => tokens.success,
        SubagentStatus::Failed => tokens.danger,
        SubagentStatus::Cancelled => tokens.text_secondary,
    };
    let status_icon = match agent.status {
        SubagentStatus::Running => Icon::Activity,
        SubagentStatus::Completed => Icon::Check,
        SubagentStatus::Failed => Icon::TriangleExclamationPoint,
        SubagentStatus::Cancelled => Icon::X,
    };
    let is_grandchild = agent
        .parent_agent_id
        .as_deref()
        .is_some_and(|pid| pid.starts_with("ag-"));
    let backend_label = backend_display_label(agent.backend, agent.acp_agent.as_deref());
    let prompt_preview = if !agent.prompt.trim().is_empty() {
        first_line_preview(&agent.prompt, 72)
    } else {
        sanitize_single_line(&agent.agent_id)
    };
    let toggle_id = agent.agent_id.clone();
    let stop_sid = agent.session_id.clone();
    let stop_aid = agent.agent_id.clone();
    let can_stop = agent.status.is_running();
    let has_worktree = agent.worktree_id.is_some();

    let mut card = div()
        .id(("subagent-card", idx))
        .when(is_grandchild, |el| el.ml(px(16.0)))
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .px(px(space::MD))
        .py(px(space::SM))
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(
            if agent.status == SubagentStatus::Failed {
                tokens.danger
            } else {
                tokens.border_hairline
            },
        ))
        .child(
            div()
                .id(("subagent-card-header", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.toggle_subagent_card(&toggle_id);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .min_w_0()
                        .flex_1()
                        .child(lucide_icon(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            12.0,
                            tokens.text_secondary,
                        ))
                        .child(lucide_icon(status_icon, 13.0, fg))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::CAPTION))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(fg))
                                .child(subagent_status_label(agent.status)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(radius::CONTROL))
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .text_size(px(font_size::CAPTION))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(backend_label),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(prompt_preview),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .flex_shrink_0()
                        .when_some(agent.branch.as_deref(), |el, branch| {
                            el.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(format!(
                                        "Worktree · {}",
                                        first_line_preview(branch, 22)
                                    )),
                            )
                        })
                        .when(has_worktree, |el| {
                            el.child(
                                div()
                                    .id(("subagent-card-review", idx))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_size(px(font_size::CAPTION))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .tooltip(text_tooltip("Open Review diff", tokens))
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        app.select_right_tab(
                                            crate::right_pane::RightPaneTab::Diffs,
                                            cx,
                                        );
                                    }))
                                    .child("Review diff"),
                            )
                        })
                        .when(can_stop, |el| {
                            el.child(
                                div()
                                    .id(("subagent-card-stop", idx))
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
                                        app.send(ClientCommand::CancelAgent {
                                            session_id: stop_sid.clone(),
                                            agent_id: stop_aid.clone(),
                                        });
                                        cx.notify();
                                    }))
                                    .child("Stop"),
                            )
                        }),
                ),
        );

    if expanded {
        let mut details = div()
            .flex()
            .flex_col()
            .gap(px(space::SM))
            .pt(px(space::XS))
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_hairline));

        if !agent.prompt.trim().is_empty() {
            details = details.child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(agent.prompt.clone()),
            );
        }

        let mut meta_parts = Vec::new();
        if let Some(ref model) = agent.model {
            meta_parts.push(format!("Model: {}", sanitize_single_line(model)));
        }
        if let Some(finished) = agent.finished_at
            && agent.created_at > 0
            && finished >= agent.created_at
        {
            let secs = (finished - agent.created_at) as u64;
            meta_parts.push(format!("Duration: {}", crate::state::format_elapsed(secs)));
        }
        if !meta_parts.is_empty() {
            details = details.child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(meta_parts.join(" · ")),
            );
        }

        if !agent.plan.is_empty() {
            let done = agent
                .plan
                .iter()
                .filter(|e| e.status == PlanEntryStatus::Completed)
                .count();
            let total = agent.plan.len();
            let mut plan_col = div().flex().flex_col().gap(px(2.0)).child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!("Plan · {done} of {total}")),
            );
            for entry in &agent.plan {
                let (e_icon, e_fg) = plan_entry_icon_and_color(entry.status, tokens);
                plan_col = plan_col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .text_size(px(font_size::CAPTION))
                        .child(lucide_icon(e_icon, 11.5, e_fg))
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(sanitize_single_line(&entry.content)),
                        )
                        .child(
                            div()
                                .text_color(ThemeTokens::color(e_fg))
                                .child(format!("({})", plan_status_label(entry.status))),
                        ),
                );
            }
            details = details.child(plan_col);
        }

        if !agent.recent_activity.is_empty() {
            let mut act_col = div().flex().flex_col().gap(px(2.0)).child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Recent activity"),
            );
            for step in &agent.recent_activity {
                let step_fg = if step.is_error {
                    tokens.danger
                } else if step.completed {
                    tokens.text_secondary
                } else {
                    tokens.accent_text
                };
                act_col = act_col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::XS))
                        .text_size(px(font_size::CAPTION))
                        .child(
                            div()
                                .font_family(mono_family)
                                .text_color(ThemeTokens::color(step_fg))
                                .child(sanitize_single_line(&step.tool_name)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(sanitize_single_line(&step.summary)),
                        ),
                );
            }
            details = details.child(act_col);
        }

        if let Some(ref stat) = agent.diff_stat {
            details = details.child(
                div()
                    .font_family(mono_family)
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(stat.clone()),
            );
        }

        if let Some(ref err) = agent.error {
            details = details.child(
                div()
                    .px(px(space::SM))
                    .py(px(space::XS))
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.status_danger_bg))
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.danger))
                    .child(err.clone()),
            );
        } else if let Some(ref summary) = agent.summary {
            details = details.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(summary.clone()),
            );
        }

        card = card.child(details);
    }

    card
}

fn plan_entry_icon_and_color(status: PlanEntryStatus, tokens: &ThemeTokens) -> (Icon, u32) {
    match status {
        PlanEntryStatus::Completed => (Icon::Check, tokens.success),
        PlanEntryStatus::InProgress => (Icon::Activity, tokens.accent_text),
        PlanEntryStatus::Failed => (Icon::TriangleExclamationPoint, tokens.danger),
        PlanEntryStatus::Cancelled => (Icon::X, tokens.text_secondary),
        PlanEntryStatus::Pending => (Icon::Clock, tokens.text_secondary),
    }
}

fn render_structured_plan_strip(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let plan = &app.state.session_plan;
    let summary = plan.summary_label().unwrap_or_default();
    let expanded = plan.expanded;

    let mut container = div()
        .id("structured-plan-strip")
        .flex()
        .flex_col()
        .rounded(px(radius::ROW))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .child(
            div()
                .id("structured-plan-toggle")
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::SM))
                .px(px(space::MD))
                .py(px(space::XS))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.toggle_session_plan();
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .min_w_0()
                        .child(lucide_icon(Icon::FileText, 13.0, tokens.text_secondary))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Plan"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(summary),
                        ),
                )
                .child(lucide_icon(
                    if expanded {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    13.0,
                    tokens.text_secondary,
                )),
        );

    if expanded {
        let mut body = div()
            .id("structured-plan-body")
            .max_h(px(180.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .px(px(space::MD))
            .py(px(space::SM))
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_hairline));

        if let Some(ref expl) = plan.explanation {
            body = body.child(
                div()
                    .text_size(px(font_size::CAPTION))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(sanitize_single_line(expl)),
            );
        }

        for entry in &plan.entries {
            let (icon, fg) = plan_entry_icon_and_color(entry.status, tokens);
            body = body.child(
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
                            .child(lucide_icon(icon, 12.0, fg))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(sanitize_single_line(&entry.content)),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(fg))
                            .child(plan_status_label(entry.status)),
                    ),
            );
        }

        container = container.child(body);
    }

    container
}

#[allow(clippy::too_many_arguments)]
fn render_message_action_row(
    idx: usize,
    source_seq: u64,
    menu_text: String,
    row_visible: bool,
    is_copied: bool,
    copy_focused: bool,
    side_focused: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let copy_fg = if is_copied {
        tokens.status_ready_text
    } else if copy_focused {
        tokens.text_primary
    } else {
        tokens.text_secondary
    };
    let copy_icon = if is_copied { Icon::Check } else { Icon::Copy };
    let copy_label = if is_copied { "Copied" } else { "Copy" };
    let side_fg = if side_focused {
        tokens.text_primary
    } else {
        tokens.text_secondary
    };

    div()
        .flex()
        .items_center()
        .gap_1()
        .opacity(if row_visible { 1.0 } else { 0.0 })
        .group_hover(format!("msg-grp-{idx}"), |s| s.opacity(1.0))
        .child(
            div()
                .id(("msg-copy-btn", idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .rounded(px(radius::TRIGGER))
                .border_1()
                .border_color(if copy_focused {
                    ThemeTokens::color(tokens.border_focus)
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .when(copy_focused, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_subtle))
                })
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .text_xs()
                .text_color(ThemeTokens::color(copy_fg))
                .tooltip(text_tooltip("Copy message as Markdown", tokens))
                .child(lucide_icon(copy_icon, 12.0, copy_fg))
                .child(copy_label)
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.copy_message_at(idx, cx);
                })),
        )
        .child(
            div()
                .id(("msg-actions-btn", idx))
                .cursor_pointer()
                .px_1p5()
                .py_0p5()
                .rounded(px(radius::TRIGGER))
                .border_1()
                .border_color(if side_focused {
                    ThemeTokens::color(tokens.border_focus)
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .when(side_focused, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_subtle))
                })
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .text_xs()
                .text_color(ThemeTokens::color(side_fg))
                .child("Open in Side Chat")
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.state
                        .open_side_from_message(source_seq, Some(menu_text.clone()));
                    cx.notify();
                })),
        )
}

fn render_message_actions_popover(
    block_idx: usize,
    source_seq: u64,
    text: String,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let show_copy = !text.is_empty();
    div()
        .id(("msg-actions-popover", source_seq))
        .absolute()
        .top(px(4.0))
        .right(px(4.0))
        .p_1()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .shadow_md()
        .flex()
        .flex_col()
        .gap_0p5()
        .when(show_copy, |el| {
            el.child(
                div()
                    .id(("msg-popover-copy", source_seq))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1()
                    .rounded(px(radius::ROW))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(lucide_icon(Icon::Copy, 12.0, tokens.text_secondary))
                    .child("Copy")
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.copy_message_at(block_idx, cx);
                    })),
            )
        })
        .child(
            div()
                .id(("msg-open-side-chat", source_seq))
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Open in Side Chat")
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.state
                        .open_side_from_message(source_seq, Some(text.clone()));
                    cx.notify();
                })),
        )
}

fn render_user_bubble(text: &str, max_width: f32, tokens: &ThemeTokens) -> impl IntoElement {
    // Keep this a column. As a row item, GPUI measures the text at a near-zero
    // width and reuses it, which wraps one character per line.
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .items_end()
        .child(
            div()
                .min_w_0()
                .max_w(px(max_width))
                .overflow_hidden()
                .px_4()
                .py_2p5()
                .rounded_xl()
                .bg(ThemeTokens::color(tokens.bg_user_bubble))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .text_sm()
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(text.to_string()),
        )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ThinkingRowPresentation {
    status_label: &'static str,
    timer_label: Option<String>,
    preview: Option<String>,
    has_detail: bool,
}

const THINKING_PREVIEW_MAX_CHARS: usize = 96;

fn normalize_single_line_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn build_thinking_row_presentation(
    thinking: &str,
    streaming: bool,
    elapsed_secs: Option<u64>,
    reduced_motion: bool,
) -> Option<ThinkingRowPresentation> {
    if thinking.trim().is_empty() {
        return None;
    }
    use unicode_segmentation::UnicodeSegmentation;
    let mut lines = thinking
        .lines()
        .rev()
        .map(sanitize_single_line)
        .map(|line| normalize_single_line_whitespace(&line))
        .filter(|line| !line.is_empty());
    let latest = lines.next()?;
    let preview = if latest.chars().count() > THINKING_PREVIEW_MAX_CHARS || lines.next().is_some() {
        let mut remaining = THINKING_PREVIEW_MAX_CHARS - 1;
        let mut start = latest.len();
        for grapheme in latest.graphemes(true).rev() {
            let Some(left) = remaining.checked_sub(grapheme.chars().count()) else {
                break;
            };
            remaining = left;
            start -= grapheme.len();
        }
        format!("…{}", &latest[start..])
    } else {
        latest
    };
    let status_label = if streaming { "Thinking" } else { "Thought" };
    let timer_label = if reduced_motion {
        None
    } else {
        elapsed_secs
            .or(streaming.then_some(0))
            .map(|secs| format!("{secs}s"))
    };
    Some(ThinkingRowPresentation {
        status_label,
        timer_label,
        preview: Some(preview),
        has_detail: true,
    })
}

fn format_thinking_detail(thinking: &str) -> String {
    sanitize_untrusted_text(thinking)
}

pub(crate) fn parse_sanitized_markdown(input: &str) -> Vec<MarkdownBlock> {
    parse_streaming_markdown(&sanitize_untrusted_text(input))
}

/// One link or code block of one rendered message. The URL (the code, for a code block)
/// keeps a stale hover, pin or "Copied" from matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkRef {
    message: (&'static str, u64),
    ordinal: usize,
    pub(crate) url: String,
}

/// The `ordinal`th code block of the transcript message at `block_idx`.
pub(crate) fn code_ref(block_idx: usize, ordinal: usize, code: String) -> LinkRef {
    LinkRef {
        message: (CHAT_MD_ID, block_idx as u64),
        ordinal,
        url: code,
    }
}

/// What the links and code blocks of one rendered message need to show state and act.
pub(crate) struct LinkUi {
    pub(super) origin: Option<(String, String)>,
    app: Entity<ZealGuiApp>,
    hovered: Option<(LinkRef, Point<Pixels>)>,
    pinned: Option<LinkRef>,
    focused: Option<MessageActionKind>,
    next_ordinal: usize,
    copied_code: Option<LinkRef>,
    next_code: usize,
    theme_mode: ThemeMode,
}

impl LinkUi {
    pub(crate) fn new(
        app: &ZealGuiApp,
        focused: Option<MessageActionKind>,
        cx: &mut Context<ZealGuiApp>,
    ) -> Self {
        Self {
            app: cx.entity(),
            origin: app.state.pull_origin.clone(),
            hovered: app.hovered_link.clone(),
            pinned: app.pinned_link.clone(),
            focused,
            next_ordinal: 0,
            copied_code: app.copied_code.clone(),
            next_code: 0,
            theme_mode: app.state.theme_mode,
        }
    }
}

pub(crate) fn render_sanitized_markdown_content(
    markdown: &str,
    appearance: &crate::theme::GuiAppearance,
    tokens: &ThemeTokens,
    id_prefix: (&'static str, u64),
    mut links: LinkUi,
) -> impl IntoElement {
    let mono_px = appearance.mono_px();
    let mono_family = appearance.mono_font_family();
    let mut container = div().w_full().min_w_0().flex().flex_col().gap_2();
    let blocks = if id_prefix.0 == CHAT_MD_ID {
        crate::markdown::parse_chat(&sanitize_untrusted_text(markdown), links.origin.as_ref())
    } else if id_prefix.0 == "pull-description"
        && let Some(origin) = &links.origin
    {
        crate::markdown::parse_pull_description(&sanitize_untrusted_text(markdown), origin)
    } else {
        parse_sanitized_markdown(markdown)
    };
    for (block_idx, block) in blocks.iter().enumerate() {
        container = container.child(render_markdown_block(
            block,
            mono_px,
            mono_family,
            tokens,
            id_prefix,
            block_idx,
            &mut links,
        ));
    }
    container
}

#[allow(clippy::too_many_arguments)]
fn render_assistant_block(
    block_idx: usize,
    thinking: &str,
    thinking_expanded: bool,
    markdown: &str,
    thinking_live: bool,
    thinking_started_at: Option<Instant>,
    finished_secs: Option<u64>,
    appearance: &crate::theme::GuiAppearance,
    tokens: &ThemeTokens,
    links: LinkUi,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let mono_family = appearance.mono_font_family();
    let reduced_motion = appearance.reduced_motion;
    let elapsed_secs = if thinking_live {
        thinking_started_at.map(|t| t.elapsed().as_secs())
    } else {
        finished_secs
    };
    let mut container = div().w_full().min_w_0().flex().flex_col().gap_2();
    if let Some(pres) =
        build_thinking_row_presentation(thinking, thinking_live, elapsed_secs, reduced_motion)
    {
        let show_detail = thinking_expanded && pres.has_detail;
        let chevron = if show_detail {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        container = container.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(("thinking-toggle", block_idx))
                        .cursor_pointer()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .focus(|s| s.border_color(ThemeTokens::color(tokens.accent)))
                        .tooltip(text_tooltip("Toggle reasoning (t)", tokens))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.toggle_thinking(block_idx);
                            cx.notify();
                        }))
                        .child(lucide_icon(chevron, 12.0, tokens.text_secondary))
                        // Finished rows keep the static mark, so nothing shifts.
                        .child(
                            ZealMark::relay_when(thinking_live, thinking_started_at)
                                .foreground(tokens)
                                .reduced_motion(reduced_motion),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(pres.status_label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .when(!show_detail, |el| {
                                    el.when_some(pres.preview, |el, preview| el.child(preview))
                                }),
                        )
                        .when_some(pres.timer_label, |el, timer| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono_family)
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(timer),
                            )
                        }),
                )
                .when(show_detail, |el| {
                    el.child(
                        div()
                            .id(("thinking-detail", block_idx))
                            .w_full()
                            .min_w_0()
                            .max_h(px(220.0))
                            .overflow_y_scroll()
                            .pl(px(59.0))
                            .pr_3()
                            .pb_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format_thinking_detail(thinking)),
                    )
                }),
        );
    }

    container.child(render_sanitized_markdown_content(
        markdown,
        appearance,
        tokens,
        (CHAT_MD_ID, block_idx as u64),
        links,
    ))
}

fn render_markdown_block(
    block: &MarkdownBlock,
    mono_px: f32,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    id_prefix: (&'static str, u64),
    block_idx: usize,
    links: &mut LinkUi,
) -> impl IntoElement {
    if let MarkdownBlock::Table {
        alignments,
        header,
        rows,
    } = block
    {
        let element_id = gpui::ElementId::NamedInteger(
            format!("{}-table", id_prefix.0).into(),
            id_prefix
                .1
                .saturating_mul(1_000)
                .saturating_add(block_idx as u64),
        );
        return render_table(
            alignments, header, rows, tokens, element_id, id_prefix, links,
        );
    }
    let mut inline = |spans| inline_content(spans, tokens, id_prefix, links);
    match block {
        MarkdownBlock::Heading { level, spans } => {
            let el = div()
                .w_full()
                .min_w_0()
                .font_weight(FontWeight::BOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(inline(spans));
            if *level <= 1 {
                el.text_lg().into_any_element()
            } else {
                el.text_base().into_any_element()
            }
        }
        MarkdownBlock::Paragraph(spans) => div()
            .w_full()
            .min_w_0()
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(inline(spans))
            .into_any_element(),
        MarkdownBlock::BulletItem(spans) => div()
            .w_full()
            .min_w_0()
            .flex()
            .gap_2()
            .pl_2()
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child("•")
            .child(div().flex_1().min_w_0().child(inline(spans)))
            .into_any_element(),
        MarkdownBlock::NumberedItem { number, spans } => div()
            .w_full()
            .min_w_0()
            .flex()
            .gap_2()
            .pl_2()
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(format!("{number}."))
            .child(div().flex_1().min_w_0().child(inline(spans)))
            .into_any_element(),
        MarkdownBlock::Blockquote(spans) => div()
            .w_full()
            .min_w_0()
            .pl_3()
            .py_1()
            .border_l_2()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child(inline(spans))
            .into_any_element(),
        MarkdownBlock::HorizontalRule => div().w_full().h(px(12.0)).into_any_element(),
        // Returned above: it needs `links` for every cell.
        MarkdownBlock::Table { .. } => gpui::Empty.into_any_element(),
        MarkdownBlock::CodeBlock { lang, code, closed } => render_code_block(
            lang.as_deref(),
            code,
            *closed,
            mono_px,
            mono_family,
            tokens,
            (
                id_prefix.0,
                id_prefix
                    .1
                    .saturating_mul(1_000)
                    .saturating_add(block_idx as u64),
            ),
            id_prefix,
            links,
        ),
    }
}

/// The preferred and narrowest width of each table column, in rems.
fn table_column_widths(
    header: &[Vec<InlineSpan>],
    rows: &[Vec<Vec<InlineSpan>>],
) -> Vec<(f32, f32)> {
    // Estimated from character counts: rows share one width per column only when
    // it does not depend on each row's own layout.
    const CHAR: f32 = 0.5;
    const PADDING: f32 = 1.5;
    (0..header.len())
        .map(|column| {
            let (mut longest, mut word) = (0, 0);
            for row in std::iter::once(header).chain(rows.iter().map(Vec::as_slice)) {
                let text: String = row
                    .get(column)
                    .into_iter()
                    .flatten()
                    .map(|span| match span {
                        InlineSpan::Text(s)
                        | InlineSpan::Bold(s)
                        | InlineSpan::Italic(s)
                        | InlineSpan::Code(s) => s.as_str(),
                        InlineSpan::Link { label, .. } => label.as_str(),
                    })
                    .collect();
                longest = longest.max(text.chars().count());
                let row_word = text.split_whitespace().map(|w| w.chars().count()).max();
                word = word.max(row_word.unwrap_or(0));
            }
            let width = |chars: usize| chars as f32 * CHAR + PADDING;
            let preferred = width(longest).clamp(3.0, 18.0);
            (preferred, preferred.min(width(word).clamp(7.5, 14.0)))
        })
        .collect()
}

/// A table fills the message and wraps its cells. Columns that cannot narrow any
/// further pan inside the table, so the transcript keeps its width.
fn render_table(
    alignments: &[CellAlign],
    header: &[Vec<InlineSpan>],
    rows: &[Vec<Vec<InlineSpan>>],
    tokens: &ThemeTokens,
    element_id: gpui::ElementId,
    message: (&'static str, u64),
    ui: &mut LinkUi,
) -> AnyElement {
    let widths = table_column_widths(header, rows);
    let min_width: f32 = widths.iter().map(|(_, min)| min).sum();
    let mut table = div()
        .flex_none()
        .w_full()
        .min_w(rems(min_width))
        .flex()
        .flex_col();
    for (index, row) in std::iter::once(header)
        .chain(rows.iter().map(Vec::as_slice))
        .enumerate()
    {
        let mut line = div()
            .w_full()
            .flex()
            .when(index == 0, |el| {
                el.font_weight(FontWeight::SEMIBOLD)
                    .border_b_1()
                    .border_color(ThemeTokens::color(tokens.border_subtle))
            })
            .when(index > 0 && index < rows.len(), |el| {
                el.border_b_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
            });
        for ((spans, align), (preferred, min)) in row.iter().zip(alignments).zip(&widths) {
            let mut cell = div()
                .flex_basis(rems(*preferred))
                .min_w(rems(*min))
                .px_3()
                .py_1p5();
            cell.style().flex_grow = Some(*preferred);
            cell.style().flex_shrink = Some(1.0);
            let cell = match align {
                CellAlign::Left => cell,
                CellAlign::Center => cell.text_center(),
                CellAlign::Right => cell.text_right(),
            };
            line = line.child(cell.child(inline_content(spans, tokens, message, ui)));
        }
        table = table.child(line);
    }

    // Wheel over the table scrolls the transcript, as over a code block.
    let mut scroller = div()
        .id(element_id)
        .w_full()
        .min_w_0()
        .flex()
        .overflow_x_scroll()
        .text_sm()
        .text_color(ThemeTokens::color(tokens.text_primary));
    scroller.style().restrict_scroll_to_axis = Some(true);
    scroller.child(table).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_code_block(
    lang: Option<&str>,
    code: &str,
    closed: bool,
    mono_px: f32,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    element_id: (&'static str, u64),
    message: (&'static str, u64),
    ui: &mut LinkUi,
) -> AnyElement {
    let block = LinkRef {
        message,
        ordinal: ui.next_code,
        url: code.to_string(),
    };
    ui.next_code += 1;
    let focused = ui.focused == Some(MessageActionKind::CopyCode(block.ordinal));
    let copied = ui.copied_code.as_ref() == Some(&block);
    let (icon, label, color) = if copied {
        (Icon::Check, "Copied", tokens.status_ready_text)
    } else {
        (Icon::Copy, "Copy code", tokens.text_secondary)
    };
    // Shown as in the Files view (tabs widened). Copy code keeps the original.
    let shown = code
        .split('\n')
        .map(reveal_hidden_characters)
        .collect::<Vec<_>>()
        .join("\n");
    let highlights = highlight_code_block(&shown, SyntaxLang::from_fence(lang), ui.theme_mode);

    // Wheel over the block scrolls the transcript. Shift+wheel and trackpads pan it.
    let mut body = div()
        .id(element_id)
        .w_full()
        .min_w_0()
        .flex()
        .overflow_x_scroll()
        .p_3()
        .font_family(mono_family)
        .text_size(px(mono_px))
        .text_color(ThemeTokens::color(tokens.text_primary));
    body.style().restrict_scroll_to_axis = Some(true);

    let app = ui.app.clone();
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_code))
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .pl_3()
                .pr_1p5()
                .pt_1()
                .text_xs()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(match (lang, closed) {
                            (Some(l), true) => l.to_string(),
                            (Some(l), false) => format!("{l} (streaming…)"),
                            (None, true) => "code".to_string(),
                            (None, false) => "code (streaming…)".to_string(),
                        }),
                )
                .child(
                    div()
                        .id(gpui::ElementId::NamedInteger(
                            format!("{}-copy", element_id.0).into(),
                            element_id.1,
                        ))
                        .cursor_pointer()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(radius::TRIGGER))
                        .border_1()
                        .border_color(if focused {
                            ThemeTokens::color(tokens.border_focus)
                        } else {
                            gpui::rgba(0x0000_0000)
                        })
                        .when(focused, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_subtle))
                        })
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .text_color(ThemeTokens::color(color))
                        .child(lucide_icon(icon, 12.0, color))
                        .child(label)
                        .on_click(move |_ev, _w, cx| {
                            cx.stop_propagation();
                            app.update(cx, |app, cx| app.copy_code(block.clone(), cx));
                        }),
                ),
        )
        .child(
            body.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child(StyledText::new(shown).with_highlights(highlights)),
            ),
        )
        .into_any_element()
}

/// Inline text of one block. Blocks with links add hover, click and the destination.
fn inline_content(
    spans: &[InlineSpan],
    tokens: &ThemeTokens,
    message: (&'static str, u64),
    ui: &mut LinkUi,
) -> AnyElement {
    let mut links: Vec<(Range<usize>, LinkRef)> = Vec::new();
    let mut offset = 0;
    for span in spans {
        let len = match span {
            InlineSpan::Text(s)
            | InlineSpan::Bold(s)
            | InlineSpan::Italic(s)
            | InlineSpan::Code(s) => s.len(),
            InlineSpan::Link { label, url } => {
                let link = LinkRef {
                    message,
                    ordinal: ui.next_ordinal,
                    url: url.clone(),
                };
                ui.next_ordinal += 1;
                links.push((offset..offset + label.len(), link));
                label.len()
            }
        };
        offset += len;
    }
    let hovered = ui
        .hovered
        .as_ref()
        .filter(|(hovered, _)| links.iter().any(|(_, link)| link == hovered));
    let is_focused = |link: &LinkRef| {
        matches!(ui.focused, Some(MessageActionKind::Link(n) | MessageActionKind::CopyLink(n))
            if n == link.ordinal)
    };
    let lit = |link: &LinkRef| is_focused(link) || hovered.is_some_and(|(h, _)| h == link);
    let text = styled_inline_text(spans, tokens, &|ordinal| {
        links.get(ordinal).is_some_and(|(_, link)| lit(link))
    });
    if links.is_empty() {
        return text.into_any_element();
    }

    let layout = text.layout().clone();
    let element_id = |kind| {
        SharedString::from(format!(
            "{kind}-{}-{}-{}",
            message.0, message.1, links[0].1.ordinal
        ))
    };
    let ranges: Vec<Range<usize>> = links.iter().map(|(range, _)| range.clone()).collect();
    let interactive = InteractiveText::new(element_id("md-link-text"), text)
        .on_click(ranges, {
            let app = ui.app.clone();
            let links = links.clone();
            move |ix, _w, cx| {
                if let Some((_, link)) = links.get(ix) {
                    app.update(cx, |app, cx| app.open_chat_link(&link.url, cx));
                }
            }
        })
        .on_hover({
            let app = ui.app.clone();
            let links = links.clone();
            move |index, event, _w, cx| {
                let over = index.and_then(|index| {
                    let (_, link) = links.iter().find(|(range, _)| range.contains(&index))?;
                    Some((link.clone(), event.position))
                });
                app.update(cx, |app, _| app.hovered_link = over);
            }
        });

    // Keyboard focus and right-click list the destination with its actions.
    let shown = links
        .iter()
        .find(|(_, link)| is_focused(link) || ui.pinned.as_ref() == Some(link));
    let panel = shown.map(|(_, link)| {
        let button = |kind: &'static str, label: &'static str, focused: bool| {
            div()
                .id(element_id(kind))
                .cursor_pointer()
                .px_1p5()
                .py_0p5()
                .rounded(px(radius::TRIGGER))
                .border_1()
                .border_color(if focused {
                    ThemeTokens::color(tokens.border_focus)
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .child(label)
        };
        let (open_app, open_url) = (ui.app.clone(), link.url.clone());
        let (copy_app, copy_url) = (ui.app.clone(), link.url.clone());
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .pl_2()
            .border_l_2()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child(div().w_full().min_w_0().child(link.url.clone()))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(
                        button(
                            "md-link-open",
                            "Open link",
                            matches!(ui.focused, Some(MessageActionKind::Link(_))),
                        )
                        .on_click(move |_ev, _w, cx| {
                            open_app.update(cx, |app, cx| {
                                app.pinned_link = None;
                                app.open_chat_link(&open_url, cx);
                            });
                        }),
                    )
                    .child(
                        button(
                            "md-link-copy",
                            "Copy link",
                            matches!(ui.focused, Some(MessageActionKind::CopyLink(_))),
                        )
                        .on_click(move |_ev, _w, cx| {
                            copy_app.update(cx, |app, cx| {
                                app.pinned_link = None;
                                app.copy_link(copy_url.clone(), cx);
                            });
                        }),
                    ),
            )
    });

    // Destination beside the pointer. Nothing is fetched to show it.
    let preview = hovered.map(|(link, position)| {
        deferred(
            anchored()
                .position(point(position.x, position.y + px(18.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(
                    div()
                        .max_w(px(420.0))
                        .px_2()
                        .py_1()
                        .rounded(px(radius::TRIGGER))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_subtle))
                        .bg(ThemeTokens::color(tokens.popover_bg()))
                        .shadow_md()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(link.url.clone())
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child("Right-click to copy"),
                        ),
                ),
        )
    });

    let right_click = {
        let app = ui.app.clone();
        let links = links.clone();
        move |event: &MouseDownEvent, _w: &mut Window, cx: &mut App| {
            let Ok(index) = layout.index_for_position(event.position) else {
                return;
            };
            if let Some((_, link)) = links.iter().find(|(range, _)| range.contains(&index)) {
                cx.stop_propagation();
                app.update(cx, |app, cx| {
                    app.hovered_link = None;
                    app.pinned_link =
                        (app.pinned_link.as_ref() != Some(link)).then(|| link.clone());
                    cx.notify();
                });
            }
        }
    };
    let leave_app = ui.app.clone();
    div()
        .id(element_id("md-links"))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .on_hover(move |inside, _w, cx| {
            if !inside {
                leave_app.update(cx, |app, cx| {
                    if app.hovered_link.take().is_some() {
                        cx.notify();
                    }
                });
            }
        })
        .child(
            div()
                .w_full()
                .min_w_0()
                .on_mouse_down(MouseButton::Right, right_click)
                .child(interactive),
        )
        .children(panel)
        .children(preview)
        .into_any_element()
}

fn styled_inline_text(
    spans: &[InlineSpan],
    tokens: &ThemeTokens,
    link_is_lit: &dyn Fn(usize) -> bool,
) -> StyledText {
    let mut link_ordinal = 0;
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let code_bg = ThemeTokens::color(tokens.bg_code);
    let accent = ThemeTokens::color(tokens.accent_text);

    for span in spans {
        let start = text.len();
        match span {
            InlineSpan::Text(s) => {
                text.push_str(s);
            }
            InlineSpan::Link { label, .. } => {
                text.push_str(label);
                highlights.push((
                    start..text.len(),
                    HighlightStyle {
                        color: Some(accent.into()),
                        background_color: link_is_lit(link_ordinal)
                            .then(|| ThemeTokens::color(tokens.accent_soft).into()),
                        underline: Some(UnderlineStyle {
                            thickness: px(1.0),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                ));
                link_ordinal += 1;
            }
            InlineSpan::Bold(s) => {
                text.push_str(s);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            font_weight: Some(FontWeight::BOLD),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Italic(s) => {
                text.push_str(s);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            font_style: Some(FontStyle::Italic),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Code(s) => {
                text.push_str(s);
                let end = text.len();
                if end > start {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(accent.into()),
                            background_color: Some(code_bg.into()),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
    }

    StyledText::new(text).with_highlights(highlights)
}

fn tool_status_visual(
    status: zeal_protocol::ToolCallStatus,
    tokens: &ThemeTokens,
) -> (Icon, u32, &'static str) {
    match status {
        zeal_protocol::ToolCallStatus::Running => (Icon::Activity, tokens.accent, "Running"),
        zeal_protocol::ToolCallStatus::Completed => (Icon::Check, tokens.success, "Completed"),
        zeal_protocol::ToolCallStatus::Cancelled => (Icon::X, tokens.text_secondary, "Cancelled"),
        zeal_protocol::ToolCallStatus::Denied => {
            (Icon::ShieldExclamationPoint, tokens.warning, "Denied")
        }
        zeal_protocol::ToolCallStatus::Failed => {
            (Icon::TriangleExclamationPoint, tokens.danger, "Failed")
        }
    }
}

fn render_tool_call_row(
    block_idx: usize,
    item_idx: usize,
    group: &ToolActivityGroup,
    reduced_motion: bool,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let item = &group.items[item_idx];
    let command = item.kind == crate::state::ToolRowKind::Run;
    let standalone = group.items.len() == 1 && command;
    let (status_icon, status_color, _) = tool_status_visual(item.status, tokens);
    let item_chevron = if item.expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let row_title = if item.target.is_empty() {
        item.tool_name.clone()
    } else {
        format!("{} · {}", item.tool_name, item.target)
    };
    let duration_label = item.formatted_duration();
    let row_id = ("tool-call-row", block_idx * 10_000 + item_idx);

    let header = div()
        .id(row_id)
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .text_xs()
        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            app.state.toggle_tool_item(block_idx, item_idx);
            cx.notify();
        }))
        .child(lucide_icon(item_chevron, 12.0, tokens.text_secondary))
        .child(lucide_icon(status_icon, 12.0, status_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(ThemeTokens::color(if item.is_error() {
                    status_color
                } else {
                    tokens.text_primary
                }))
                .child(row_title),
        )
        .when_some(item.result_summary.clone(), |el, summary| {
            el.child(
                div()
                    .max_w(px(220.0))
                    .truncate()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(summary),
            )
        })
        .when_some(duration_label, |el, dur| {
            el.child(
                div()
                    .font_family(mono_family)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(dur),
            )
        });
    let mut container = div()
        .flex()
        .flex_col()
        .gap_1()
        .when(!standalone || !item.expanded, |el| el.child(header));

    if item.expanded {
        let total_lines = item.output_line_count();
        let shown_lines = item.inline_lines_shown.min(total_lines);
        let visible_output = if item.output.is_empty() {
            None
        } else {
            Some(
                item.output
                    .lines()
                    .take(item.inline_lines_shown)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        let has_local_more = total_lines > shown_lines;
        let show_truncation_bar =
            has_local_more || item.has_more_output || item.truncated_at_capture;
        let trunc_note = if has_local_more {
            format!("Showing {shown_lines} of {total_lines} lines")
        } else if item.has_more_output {
            format!(
                "Loaded {} of {}",
                crate::state::format_bytes_compact(item.output.len() as u64),
                crate::state::format_bytes_compact(item.total_output_bytes)
            )
        } else if item.truncated_at_capture {
            if item.total_output_bytes > item.output.len() as u64 {
                format!(
                    "Output truncated at {} of {} (configured limit)",
                    crate::state::format_bytes_compact(item.output.len() as u64),
                    crate::state::format_bytes_compact(item.total_output_bytes)
                )
            } else {
                "Output truncated (configured limit)".to_string()
            }
        } else {
            String::new()
        };

        let mut detail_box = div()
            .min_w_0()
            .ml(px(if standalone { 52.0 } else { 48.0 }))
            .mr_2()
            .when(command, |el| {
                el.rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_code))
                    .px_3()
                    .py_2()
                    .font_family(mono_family)
            })
            .flex()
            .flex_col()
            .gap_1()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_secondary));

        if let Some(detail) = item
            .detail
            .as_ref()
            .or_else(|| (!item.target.is_empty()).then_some(&item.target))
        {
            let mut input = detail.as_str();
            if command
                && input.starts_with("cwd: ")
                && let Some((cwd, line)) = input.split_once('\n')
            {
                detail_box = detail_box.child(cwd.to_owned());
                input = line;
            }
            detail_box = detail_box.child(
                div()
                    .flex()
                    .gap_2()
                    .font_family(mono_family)
                    .when(command, |el| {
                        el.child(
                            div()
                                .text_color(ThemeTokens::color(tokens.accent))
                                .child("$"),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(input.to_owned()),
                    ),
            );
        }
        if let Some(out) = visible_output {
            detail_box = detail_box.child(div().font_family(mono_family).child(out));
        } else if command && !show_truncation_bar {
            match item.status {
                zeal_protocol::ToolCallStatus::Running => {
                    detail_box = detail_box.child("Waiting for output\u{2026}")
                }
                zeal_protocol::ToolCallStatus::Completed => {
                    detail_box = detail_box.child("No output reported")
                }
                _ => {}
            }
        }
        if let Some(summary) = &item.result_summary
            && (standalone || item.is_error())
        {
            detail_box = detail_box.child(
                div()
                    .when(item.is_error(), |el| {
                        el.text_color(ThemeTokens::color(status_color))
                    })
                    .child(summary.clone()),
            );
        }

        if show_truncation_bar {
            let can_request_more = has_local_more || (item.has_more_output && !item.loading_more);
            let btn_content = if item.loading_more {
                super::Loading::inline("Loading…", tokens, reduced_motion)
                    .key(format!("tool-more-{block_idx}-{item_idx}"))
                    .immediate_label()
                    .text_size(font_size::CAPTION)
                    .color_secondary(tokens.text_primary)
                    .into_any_element()
            } else if has_local_more {
                "Show more".into_any_element()
            } else {
                "Load more output".into_any_element()
            };
            detail_box = detail_box.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_1()
                    .border_t_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .child(
                        div()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(trunc_note),
                    )
                    .when(can_request_more || item.loading_more, |el| {
                        el.child(
                            div()
                                .id(("tool-more-btn", block_idx * 10_000 + item_idx))
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    if let Some(cmd) =
                                        app.state.show_more_tool_output(block_idx, item_idx)
                                    {
                                        app.send_commands(vec![cmd]);
                                    }
                                    cx.notify();
                                }))
                                .child(btn_content),
                        )
                    }),
            );
        }

        container = container.child(detail_box);
    }

    container
}

fn inline_summary(blocks: &[ChatBlock], index: usize) -> Option<&crate::state::TurnSummaryBlock> {
    if let [
        ChatBlock::Assistant {
            streaming: false,
            markdown,
            ..
        },
        ChatBlock::TurnSummary(block),
        ..,
    ] = blocks.get(index..)?
        && !markdown.trim().is_empty()
        && block.summary.outcome == zeal_protocol::TurnOutcome::Completed
        && !block.summary.is_meaningful_coding_turn()
    {
        return Some(block);
    }
    None
}

fn format_turn_usage_segments(
    models: &[String],
    elapsed_ms: Option<u64>,
    usage: &zeal_protocol::TurnUsageSummary,
) -> Vec<String> {
    let mut parts = Vec::new();
    if !models.is_empty() {
        let joined = models
            .iter()
            .map(|m| sanitize_single_line(m))
            .filter(|m| !m.is_empty())
            .collect::<Vec<_>>()
            .join(" → ");
        if !joined.is_empty() {
            parts.push(joined);
        }
    }
    if let Some(ms) = elapsed_ms {
        parts.push(crate::state::format_duration_ms(ms));
    }
    use crate::state::format_token_count;
    if let Some(input) = usage.input_tokens {
        let mut label = format!("{} in", format_token_count(input));
        if let Some(cached) = usage.cached_tokens.filter(|n| *n > 0) {
            label.push_str(&format!(" ({} cached)", format_token_count(cached)));
        }
        parts.push(label);
    }
    if let Some(output) = usage.output_tokens {
        parts.push(format!("{} out", format_token_count(output)));
    }
    if let Some(micros) = usage.cost_micros
        && micros > 0
    {
        let dollars = micros as f64 / 1_000_000.0;
        let cost = if dollars < 0.01 {
            format!("Est. ${dollars:.3}")
        } else {
            format!("Est. ${dollars:.2}")
        };
        parts.push(cost);
    }
    parts
}

fn turn_outcome_visual(
    outcome: zeal_protocol::TurnOutcome,
    has_failed_checks: bool,
    tokens: &ThemeTokens,
) -> (Icon, &'static str, u32) {
    match outcome {
        zeal_protocol::TurnOutcome::Completed => {
            if has_failed_checks {
                (Icon::TriangleExclamationPoint, "Completed", tokens.warning)
            } else {
                (Icon::Check, "Completed", tokens.success)
            }
        }
        zeal_protocol::TurnOutcome::Failed => {
            (Icon::TriangleExclamationPoint, "Failed", tokens.danger)
        }
        zeal_protocol::TurnOutcome::Cancelled => (Icon::Square, "Stopped", tokens.text_secondary),
        zeal_protocol::TurnOutcome::Interrupted => (
            Icon::TriangleExclamationPoint,
            "Interrupted",
            tokens.warning,
        ),
    }
}

fn is_empty_assistant_block(thinking: &str, markdown: &str, streaming: bool) -> bool {
    !streaming && thinking.trim().is_empty() && markdown.trim().is_empty()
}

fn paired_stopped_recovery_for_summary<'a>(
    blocks: &'a [ChatBlock],
    idx: usize,
    summary: &crate::state::TurnSummaryBlock,
) -> Option<&'a crate::state::RecoveryBlock> {
    if summary.summary.outcome != zeal_protocol::TurnOutcome::Cancelled {
        return None;
    }
    match blocks.get(idx + 1) {
        Some(ChatBlock::Recovery(recovery))
            if recovery.kind == TurnFailureKind::Interrupted
                && recovery.turn_seq == summary.summary.turn_seq =>
        {
            Some(recovery.as_ref())
        }
        _ => None,
    }
}

fn paired_stopped_summary_for_recovery(
    blocks: &[ChatBlock],
    idx: usize,
    turn_seq: u64,
) -> Option<&crate::state::TurnSummaryBlock> {
    let prev = idx.checked_sub(1)?;
    match blocks.get(prev) {
        Some(ChatBlock::TurnSummary(summary))
            if summary.summary.outcome == zeal_protocol::TurnOutcome::Cancelled
                && summary.summary.turn_seq == turn_seq =>
        {
            Some(summary.as_ref())
        }
        _ => None,
    }
}

fn stopped_row_detail(reason: &str) -> Option<String> {
    let cleaned = sanitize_untrusted_text(reason);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "You stopped this response." {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Renders one quiet, assistant-axis inline row for a user-stopped turn.
#[allow(clippy::too_many_arguments)]
fn render_stopped_turn_row(
    app: &ZealGuiApp,
    block_idx: usize,
    summary_pair: Option<(usize, &crate::state::TurnSummaryBlock)>,
    recovery: Option<&crate::state::RecoveryBlock>,
    can_act: bool,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let summary_idx = summary_pair.map(|(i, _)| i);
    let summary_block = summary_pair.map(|(_, b)| b);
    let elapsed_label = summary_block
        .and_then(|b| b.summary.elapsed_ms)
        .map(crate::state::format_duration_ms);
    let checkpoint_id = summary_block.and_then(|b| b.summary.checkpoint_id.clone());
    let checkpoint_failed = summary_block.and_then(|b| b.summary.checkpoint_failed.clone());
    let detail_note = recovery.and_then(|r| stopped_row_detail(&r.reason));
    let side_effects = recovery.filter(|r| r.had_side_effects).map(|r| {
        let names = sanitize_single_line(&r.affected_tools.join(", "));
        if r.ambiguous_tools {
            format!("Check before you retry. These tools may not have finished: {names}")
        } else {
            format!("Tools already made changes: {names}")
        }
    });
    let show_continue = can_act && recovery.is_some_and(crate::state::RecoveryBlock::can_continue);
    let show_retry = can_act && recovery.is_some();
    let has_coding_details = summary_block.is_some_and(|b| b.summary.is_meaningful_coding_turn());
    let details_expanded = summary_block.is_some_and(|b| b.expanded);

    let row = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_2()
        .gap_y_1()
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .child(lucide_icon(Icon::Square, 12.0, tokens.text_secondary))
                .child(
                    div()
                        .whitespace_nowrap()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Stopped"),
                )
                .when_some(elapsed_label, |el, elapsed| {
                    el.child(
                        div()
                            .whitespace_nowrap()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!("· {elapsed}")),
                    )
                }),
        )
        .when(show_retry, |el| {
            el.child(
                div()
                    .id(("stopped-retry", block_idx))
                    .tab_index(0)
                    .cursor_pointer()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(crate::theme::radius::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                    .focus(super::provider_login::focus_style(tokens))
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.retry_turn(cx);
                    }))
                    .child("Retry"),
            )
        })
        .when(show_continue, |el| {
            el.child(
                div()
                    .id(("stopped-continue", block_idx))
                    .tab_index(0)
                    .cursor_pointer()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(crate::theme::radius::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .hover(|s| {
                        s.bg(ThemeTokens::color(tokens.surface_subtle))
                            .text_color(ThemeTokens::color(tokens.text_primary))
                    })
                    .focus(super::provider_login::focus_style(tokens))
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.continue_turn(cx);
                    }))
                    .child("Continue"),
            )
        })
        .when_some(checkpoint_id, |el, id| {
            el.child(
                div()
                    .id(("stopped-checkpoint", block_idx))
                    .tab_index(0)
                    .cursor_pointer()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .rounded(px(crate::theme::radius::TRIGGER))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .hover(|s| {
                        s.bg(ThemeTokens::color(tokens.surface_active_item))
                            .text_color(ThemeTokens::color(tokens.text_primary))
                    })
                    .focus(super::provider_login::focus_style(tokens))
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.open_checkpoint_in_history(id.clone(), cx);
                    }))
                    .child("View checkpoint"),
            )
        })
        .when(has_coding_details, |el| {
            if let Some(toggle_idx) = summary_idx {
                el.child(
                    div()
                        .id(("stopped-details-toggle", toggle_idx))
                        .tab_index(0)
                        .cursor_pointer()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(crate::theme::radius::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .hover(|s| {
                            s.bg(ThemeTokens::color(tokens.surface_subtle))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                        })
                        .focus(super::provider_login::focus_style(tokens))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.toggle_turn_summary(toggle_idx);
                            cx.notify();
                        }))
                        .child(lucide_icon(
                            if details_expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            11.0,
                            tokens.text_secondary,
                        ))
                        .child("Details"),
                )
            } else {
                el
            }
        });

    let coding_details = if has_coding_details && details_expanded {
        summary_pair.map(|(s_idx, block)| {
            render_turn_summary_body(app, s_idx, &block.summary, mono_family, false, tokens, cx)
        })
    } else {
        None
    };

    div()
        .id(("turn-stopped", block_idx))
        .w_full()
        .min_w_0()
        .py_0p5()
        .flex()
        .flex_col()
        .gap_1p5()
        .text_xs()
        .child(row)
        .when_some(detail_note, |el, note| {
            el.child(
                div()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(note),
            )
        })
        .when_some(side_effects, |el, tools| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(lucide_icon(
                        Icon::TriangleExclamationPoint,
                        12.0,
                        tokens.warning,
                    ))
                    .child(div().flex_1().min_w_0().child(tools)),
            )
        })
        .when_some(checkpoint_failed, |el, reason| {
            el.child(
                div()
                    .text_color(ThemeTokens::color(tokens.warning))
                    .child(format!("Checkpoint unavailable: {reason}")),
            )
        })
        .when_some(coding_details, |el, body| el.child(body))
}

fn category_chip_text_and_color(
    label: &str,
    status: zeal_protocol::TurnCategoryStatus,
    tokens: &ThemeTokens,
) -> (String, String, u32) {
    match status {
        zeal_protocol::TurnCategoryStatus::Passed => (
            format!("{label} ✓"),
            format!("{label} passed"),
            tokens.success,
        ),
        zeal_protocol::TurnCategoryStatus::PassedStale => (
            format!("{label} ↻"),
            format!("{label} passed before later edit"),
            tokens.warning,
        ),
        zeal_protocol::TurnCategoryStatus::Failed => (
            format!("{label} ✗"),
            format!("{label} failed"),
            tokens.danger,
        ),
        zeal_protocol::TurnCategoryStatus::Aborted => (
            format!("{label} !"),
            format!("{label} aborted"),
            tokens.warning,
        ),
        zeal_protocol::TurnCategoryStatus::Inconclusive => (
            format!("{label} ?"),
            format!("{label} result unknown"),
            tokens.warning,
        ),
        zeal_protocol::TurnCategoryStatus::Unrun => (
            format!("{label} —"),
            format!("{label} not run"),
            tokens.text_secondary,
        ),
    }
}

/// Explains a turn that did not complete, and offers ways to go on while it is the latest.
fn render_recovery(
    block_idx: usize,
    block: &crate::state::RecoveryBlock,
    can_act: bool,
    backend: BackendKind,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let color = match block.kind {
        TurnFailureKind::Auth | TurnFailureKind::Other => tokens.danger,
        TurnFailureKind::RateLimit | TurnFailureKind::DaemonRestarted => tokens.warning,
        TurnFailureKind::Interrupted => tokens.text_secondary,
    };
    let icon = match block.kind {
        TurnFailureKind::RateLimit => Icon::Clock,
        TurnFailureKind::Interrupted => Icon::Square,
        _ => Icon::TriangleExclamationPoint,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX));
    let reset = block.reset_at_unix.map(|at| reset_text(at, now));
    let reason = sanitize_untrusted_text(&block.reason);
    let (body, details) = match block.kind.explanation() {
        Some(text) => (text.to_string(), Some(reason)),
        None => (reason, None),
    };
    let tools = block.had_side_effects.then(|| {
        let names = sanitize_single_line(&block.affected_tools.join(", "));
        if block.ambiguous_tools {
            format!("Check before you retry. These tools may not have finished: {names}")
        } else {
            format!("Tools already made changes: {names}")
        }
    });
    let continue_first = block.can_continue();
    let button = |id: &'static str, label: &'static str, primary: bool| {
        div()
            .id((id, block_idx))
            .cursor_pointer()
            .px_2p5()
            .py_1()
            .rounded(px(crate::theme::radius::TRIGGER))
            .bg(ThemeTokens::color(if primary {
                tokens.accent
            } else {
                tokens.surface_subtle
            }))
            .text_color(ThemeTokens::color(if primary {
                tokens.surface_canvas
            } else {
                tokens.text_primary
            }))
            .child(label)
    };
    let continue_button = continue_first.then(|| {
        button("recovery-continue", "Continue", true).on_click(cx.listener(|app, _ev, _w, cx| {
            app.continue_turn(cx);
        }))
    });
    let retry_button = button("recovery-retry", "Retry", !continue_first).on_click(cx.listener(
        |app, _ev, _w, cx| {
            app.retry_turn(cx);
        },
    ));
    let keys_button =
        (block.kind == TurnFailureKind::Auth && backend == BackendKind::Native).then(|| {
            button("recovery-keys", "API Keys", false).on_click(cx.listener(|app, _ev, _w, cx| {
                app.open_settings(SettingsSection::Models, cx);
            }))
        });
    let sign_in_again_button = (block.kind == TurnFailureKind::Auth
        && matches!(backend, BackendKind::Claude | BackendKind::Codex))
    .then(|| {
        button("recovery-sign-in-again", "Sign in again", false)
            .tab_index(0)
            .focus(super::provider_login::focus_style(tokens))
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.state.provider_login.expand(backend);
                app.open_settings(SettingsSection::Agents, cx);
            }))
    });
    let switch_button = (block.kind != TurnFailureKind::Interrupted).then(|| {
        button("recovery-switch", "Switch Provider", false).on_click(cx.listener(
            |app, _ev, _w, cx| {
                cx.stop_propagation();
                app.open_provider_menu(cx);
            },
        ))
    });

    div()
        .id(("recovery", block_idx))
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .px_3()
        .py_2()
        .flex()
        .flex_col()
        .gap_1p5()
        .text_xs()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(lucide_icon(icon, 13.0, color))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(block.kind.title()),
                )
                .when_some(reset, |el, reset| {
                    el.child(
                        div()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(reset),
                    )
                }),
        )
        .child(
            div()
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(body),
        )
        .when_some(tools, |el, tools| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(lucide_icon(
                        Icon::TriangleExclamationPoint,
                        12.0,
                        tokens.warning,
                    ))
                    .child(div().flex_1().min_w_0().child(tools)),
            )
        })
        .when_some(block.hint.clone(), |el, hint| {
            el.child(
                div()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(hint),
            )
        })
        .when_some(details, |el, details| {
            let expanded = block.details_expanded;
            el.child(
                div()
                    .id(("recovery-details", block_idx))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(lucide_icon(
                        if expanded {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        },
                        12.0,
                        tokens.text_secondary,
                    ))
                    .child("Provider message")
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.state.toggle_recovery_details(block_idx);
                        cx.notify();
                    })),
            )
            .when(expanded, |el| {
                el.child(
                    div()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(details),
                )
            })
        })
        .when(can_act, |el| {
            el.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_0p5()
                    .children(continue_button)
                    .child(retry_button)
                    .children(sign_in_again_button)
                    .children(keys_button)
                    .children(switch_button),
            )
        })
}

/// The one row that stands for a completed turn's intermediate work.
fn render_work_row(
    app: &ZealGuiApp,
    fold: &WorkFold,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let summary_idx = fold.summary;
    let elapsed = match app.state.blocks.get(summary_idx) {
        Some(ChatBlock::TurnSummary(turn)) => turn.summary.elapsed_ms,
        _ => None,
    };
    let label = elapsed.map_or_else(
        || "Worked".to_string(),
        |ms| format!("Worked for {}", crate::state::format_duration_ms(ms)),
    );
    let focused = app.state.focused_message_action
        == Some(crate::state::MessageActionFocus {
            block_idx: summary_idx,
            action: MessageActionKind::ToggleWork,
        });
    let fg = if focused {
        tokens.text_primary
    } else {
        tokens.text_secondary
    };
    div().flex().child(
        div()
            .id(("work-toggle", summary_idx))
            .tab_index(0)
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_1()
            // The label starts on the answer's text axis.
            .ml(px(-5.0))
            .px_1()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if focused {
                ThemeTokens::color(tokens.border_focus)
            } else {
                gpui::rgba(0x0000_0000)
            })
            .when(focused, |el| {
                el.bg(ThemeTokens::color(tokens.surface_subtle))
            })
            .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
            .text_xs()
            .text_color(ThemeTokens::color(fg))
            .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.state.toggle_work(summary_idx);
                cx.notify();
            }))
            .child(label)
            .child(lucide_icon(
                if fold.expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                12.0,
                fg,
            )),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_turn_summary(
    app: &ZealGuiApp,
    block_idx: usize,
    block: &crate::state::TurnSummaryBlock,
    explained_below: bool,
    timed_above: bool,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    use zeal_protocol::{TurnChangesScope, TurnCheckKind, TurnOutcome};

    let summary = &block.summary;
    let elapsed_ms = summary.elapsed_ms.filter(|_| !timed_above);
    let meta_parts = format_turn_usage_segments(&summary.models, elapsed_ms, &summary.usage);
    let meta_text = meta_parts.join(" · ");

    // Tier 1: Ordinary completed chat reply — quiet borderless single-line muted footer.
    if !summary.is_meaningful_coding_turn() && summary.outcome == TurnOutcome::Completed {
        if meta_text.is_empty() {
            return div().into_any_element();
        }
        return div()
            .id(("turn-summary-casual", block_idx))
            .w_full()
            .pt_0p5()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child(meta_text)
            .into_any_element();
    }

    let (outcome_icon, outcome_label, outcome_color) =
        turn_outcome_visual(summary.outcome, summary.has_failed_checks(), tokens);

    // Tier 2: Non-completed ordinary reply — compact single-row strip.
    if !summary.is_meaningful_coding_turn() {
        let cp_id = summary.checkpoint_id.clone();
        return div()
            .id(("turn-summary-strip", block_idx))
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .bg(ThemeTokens::color(tokens.bg_surface))
            .px_3()
            .py_1p5()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_xs()
            .child(lucide_icon(outcome_icon, 13.0, outcome_color))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(outcome_color))
                    .child(outcome_label),
            )
            .when(!meta_text.is_empty(), |el| {
                el.child(
                    div()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(meta_text),
                )
            })
            .when_some(
                summary.reason.clone().filter(|_| !explained_below),
                |el, reason| {
                    el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(reason),
                    )
                },
            )
            .when_some(cp_id, |el, id| {
                el.child(
                    div()
                        .id(("turn-summary-strip-cp", block_idx))
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.open_checkpoint_in_history(id.clone(), cx);
                        }))
                        .child("View checkpoint"),
                )
            })
            .into_any_element();
    }

    // Tier 3: Meaningful coding turn — inline work summary.
    let chevron_icon = if block.expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let diff_header = match &summary.changes.scope {
        TurnChangesScope::Unavailable { .. } => Some("Diff unavailable".to_string()),
        _ if summary.changes.total_files > 0 => {
            let noun = if summary.changes.total_files == 1 {
                "file"
            } else {
                "files"
            };
            Some(format!(
                "{} {noun} · +{} −{}",
                summary.changes.total_files,
                summary.changes.total_added,
                summary.changes.total_removed
            ))
        }
        _ => None,
    };

    let show_check_chips = !summary.checks.is_empty() || summary.changes.total_files > 0;
    let categories = [
        ("Build", TurnCheckKind::Build),
        ("Lint", TurnCheckKind::Lint),
        ("Test", TurnCheckKind::Test),
    ];

    let mut header = div()
        .id(("turn-summary-header", block_idx))
        .cursor_pointer()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1()
        .text_xs()
        .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            app.state.toggle_turn_summary(block_idx);
            cx.notify();
        }))
        .child(lucide_icon(chevron_icon, 13.0, tokens.text_secondary))
        .child(lucide_icon(outcome_icon, 13.0, outcome_color))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(outcome_color))
                .child(outcome_label),
        )
        .when(!meta_text.is_empty(), |el| {
            el.child(
                div()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(meta_text),
            )
        })
        .when_some(diff_header, |el, diff_text| {
            el.child(
                div()
                    .font_family(mono_family)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(diff_text),
            )
        });

    if show_check_chips && !block.expanded {
        for (cat_idx, (cat_label, kind)) in categories.iter().enumerate() {
            let status = summary.category_status(*kind);
            if status == zeal_protocol::TurnCategoryStatus::Unrun {
                continue;
            }
            let (chip_text, chip_tip, chip_color) =
                category_chip_text_and_color(cat_label, status, tokens);
            header = header.child(
                div()
                    .id(("turn-summary-chip", block_idx * 4 + cat_idx))
                    .text_color(ThemeTokens::color(chip_color))
                    .tooltip(super::text_tooltip(chip_tip, tokens))
                    .child(chip_text),
            );
        }
    }

    let mut card = div().w_full().child(header);

    if block.expanded {
        let mut body =
            render_turn_summary_body(app, block_idx, summary, mono_family, true, tokens, cx);
        if summary.checkpoint_id.is_some() || summary.checkpoint_failed.is_some() {
            let cp_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when_some(summary.checkpoint_id.clone(), |el, id| {
                    let extra_shell = summary.pre_shell_checkpoint_ids.len();
                    el.child(
                        div()
                            .id(("turn-summary-cp", block_idx))
                            .cursor_pointer()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.open_checkpoint_in_history(id.clone(), cx);
                            }))
                            .child("View checkpoint"),
                    )
                    .when(extra_shell > 0, |el2| {
                        el2.child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(format!("+{extra_shell} pre-shell")),
                        )
                    })
                })
                .when_some(summary.checkpoint_failed.clone(), |el, reason| {
                    el.child(
                        div()
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child(format!("Checkpoint unavailable: {reason}")),
                    )
                });
            body = body.child(cp_row);
        }

        card = card.child(body);
    }

    card.into_any_element()
}

fn render_turn_summary_body(
    app: &ZealGuiApp,
    block_idx: usize,
    summary: &zeal_protocol::TurnSummary,
    mono_family: &'static str,
    standalone: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    use zeal_protocol::{
        ChangeFileKind, ChangeUnavailableReason, TurnChangesScope, TurnCheckOutcome,
        TurnCheckSource, TurnOutcome, TurnPullRequestSource,
    };

    let mut body = div()
        .pl(px(if standalone { 52.0 } else { 12.0 }))
        .pr_2()
        .py_1()
        .flex()
        .flex_col()
        .gap_2()
        .text_xs();

    // Outcome reason (Failed / Interrupted).
    if let Some(reason) = &summary.reason {
        let reason_col = if summary.outcome == TurnOutcome::Failed {
            tokens.danger
        } else {
            tokens.warning
        };
        body = body.child(
            div()
                .text_color(ThemeTokens::color(reason_col))
                .child(reason.clone()),
        );
    }

    // Verification checks section.
    if !summary.checks.is_empty() {
        let mut checks_col = div().flex().flex_col().gap_1();
        for check in &summary.checks {
            let source_lbl = match check.source {
                TurnCheckSource::Shell => "$",
                TurnCheckSource::Hook => "hook",
                TurnCheckSource::Lsp => "lsp",
            };
            let (status_lbl, status_col) = match check.outcome {
                TurnCheckOutcome::Passed if check.stale => ("Passed (stale)", tokens.warning),
                TurnCheckOutcome::Passed => ("Passed", tokens.success),
                TurnCheckOutcome::Failed => ("Failed", tokens.danger),
                TurnCheckOutcome::Aborted => ("Aborted", tokens.warning),
                TurnCheckOutcome::Inconclusive => ("Unknown", tokens.warning),
            };
            checks_col = checks_col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_family(mono_family)
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(source_lbl),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_family)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(check.label.clone()),
                    )
                    .child(
                        div()
                            .text_color(ThemeTokens::color(status_col))
                            .child(status_lbl),
                    ),
            );
        }
        body = body.child(checks_col);
    }

    // Changed files section.
    match &summary.changes.scope {
        TurnChangesScope::Unavailable { reason } => {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!("Changes unavailable: {reason}")),
                    )
                    .child(
                        div()
                            .id(("turn-summary-open-review-unavail", block_idx))
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.open_changes_review(None, cx);
                            }))
                            .child("Open in Review"),
                    ),
            );
        }
        TurnChangesScope::TurnDelta | TurnChangesScope::SessionCheckout
            if !summary.changes.files.is_empty() =>
        {
            let heading = if matches!(summary.changes.scope, TurnChangesScope::SessionCheckout) {
                "Session checkout changes"
            } else {
                "Changes in this turn"
            };
            let mut files_col = div().flex().flex_col().gap_1().child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(heading),
                    )
                    .child(
                        div()
                            .id(("turn-summary-open-review", block_idx))
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.open_changes_review(None, cx);
                            }))
                            .child("Open in Review"),
                    ),
            );

            for (f_idx, file) in summary.changes.files.iter().take(8).enumerate() {
                let (badge, badge_col) = match file.kind {
                    ChangeFileKind::Added => ("A", tokens.success),
                    ChangeFileKind::Modified => ("M", tokens.accent),
                    ChangeFileKind::Deleted => ("D", tokens.danger),
                    ChangeFileKind::Renamed => ("R", tokens.warning),
                    ChangeFileKind::Conflicted => ("!", tokens.danger),
                };
                let stat_text = if let Some(unavail) = file.unavailable {
                    match unavail {
                        ChangeUnavailableReason::Binary => "Binary".to_string(),
                        ChangeUnavailableReason::Oversized => "Oversized".to_string(),
                        ChangeUnavailableReason::UnsupportedText => "Non-UTF8".to_string(),
                        ChangeUnavailableReason::Conflicted => "Conflicted".to_string(),
                        ChangeUnavailableReason::MissingOrUnreadable => "Unreadable".to_string(),
                    }
                } else if let (Some(a), Some(r)) = (file.added_lines, file.removed_lines) {
                    format!("+{a} −{r}")
                } else {
                    String::new()
                };
                let click_path = file.path.clone();
                let display_path = match &file.old_path {
                    Some(old) => format!("{old} → {}", file.path),
                    None => file.path.clone(),
                };
                files_col = files_col.child(
                    div()
                        .id(("turn-summary-file", block_idx * 16 + f_idx))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.open_changes_review(Some(click_path.clone()), cx);
                        }))
                        .child(
                            div()
                                .font_family(mono_family)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(badge_col))
                                .child(badge),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono_family)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(display_path),
                        )
                        .when(!stat_text.is_empty(), |el| {
                            el.child(
                                div()
                                    .font_family(mono_family)
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(stat_text),
                            )
                        }),
                );
            }

            let extra_count = summary.changes.total_files.saturating_sub(8);
            if extra_count > 0 {
                files_col = files_col.child(
                    div()
                        .id(("turn-summary-more-files", block_idx))
                        .cursor_pointer()
                        .text_color(ThemeTokens::color(tokens.accent))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.open_changes_review(None, cx);
                        }))
                        .child(format!("+{extra_count} more in Review")),
                );
            }
            body = body.child(files_col);
        }
        _ => {}
    }

    // Associated PRs section.
    if !summary.pull_requests.is_empty() {
        let mut prs_col = div().flex().flex_col().gap_1();
        for (p_idx, pr) in summary.pull_requests.iter().enumerate() {
            let pr_open = pr.clone();
            let pr_copy = pr.clone();
            let src_lbl = match pr.source {
                TurnPullRequestSource::Linked => "Linked",
                TurnPullRequestSource::ObservedInToolOutput => "From tool",
            };
            let repo = app.state.shown_name(&format!("{}/{}", pr.owner, pr.repo));
            let mut label = format!("{repo}#{}", pr.number);
            if let Some(title) = &pr.title {
                label.push_str(" · ");
                label.push_str(title);
            }
            prs_col = prs_col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(label),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .rounded_sm()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(src_lbl),
                    )
                    .child(
                        div()
                            .id(("turn-summary-pr-open", block_idx * 16 + p_idx))
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .text_color(ThemeTokens::color(tokens.accent))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.open_turn_pr_url(&pr_open, cx);
                            }))
                            .child("Open PR"),
                    )
                    .child(
                        div()
                            .id(("turn-summary-pr-copy", block_idx * 16 + p_idx))
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.copy_turn_pr_url(&pr_copy, cx);
                            }))
                            .child("Copy"),
                    ),
            );
        }
        body = body.child(prs_col);
    }

    body
}

fn render_tool_group(
    block_idx: usize,
    group: &ToolActivityGroup,
    compact: bool,
    reduced_motion: bool,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let chevron_icon = if group.expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let (group_icon, icon_color) = if group.has_running() {
        (Icon::Activity, tokens.accent)
    } else if group.has_error() {
        if group.has_denied()
            && !group
                .items
                .iter()
                .any(|i| i.status == zeal_protocol::ToolCallStatus::Failed)
        {
            (Icon::ShieldExclamationPoint, tokens.warning)
        } else {
            (Icon::TriangleExclamationPoint, tokens.danger)
        }
    } else if group.has_cancelled() {
        (Icon::X, tokens.text_secondary)
    } else {
        (Icon::Check, tokens.success)
    };
    let header_text_color = if group.has_error() {
        tokens.text_primary
    } else {
        tokens.text_secondary
    };
    let total_dur = group
        .total_duration_ms()
        .map(crate::state::format_duration_ms);

    let mut card = div().w_full().child(
        div()
            .id(("tool-group-header", block_idx))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_2()
            .px_2p5()
            .when(compact, |el| el.py_0p5())
            .when(!compact, |el| el.py_1())
            .text_xs()
            .text_color(ThemeTokens::color(header_text_color))
            .hover(|s| s.text_color(ThemeTokens::color(tokens.text_primary)))
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.state.toggle_tool_group(block_idx);
                cx.notify();
            }))
            .child(lucide_icon(chevron_icon, 13.0, tokens.text_secondary))
            .child(lucide_icon(group_icon, 13.0, icon_color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(group.summary_label()),
            )
            .when_some(total_dur, |el, dur| {
                el.child(
                    div()
                        .font_family(mono_family)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(dur),
                )
            }),
    );

    // Keep actionable errors and denials visible directly under a collapsed group header.
    if !group.expanded {
        let actionable = group.actionable_items();
        if !actionable.is_empty() {
            let mut callouts = div().flex().flex_col().gap_1().px_3().pb_2().pt_0p5();
            for item_idx in actionable {
                let item = &group.items[item_idx];
                let (s_icon, s_color, s_label) = tool_status_visual(item.status, tokens);
                let msg = item
                    .result_summary
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(s_label);
                let target = if item.target.is_empty() {
                    item.tool_name.clone()
                } else {
                    format!("{} · {}", item.tool_name, item.target)
                };
                callouts = callouts.child(
                    div()
                        .id(("tool-error-callout", block_idx * 10_000 + item_idx))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                        .text_xs()
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.open_tool_item(block_idx, item_idx);
                            cx.notify();
                        }))
                        .child(lucide_icon(s_icon, 12.0, s_color))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(s_color))
                                .child(s_label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("{target} — {msg}")),
                        ),
                );
            }
            card = card.child(callouts);
        }
    }

    if group.expanded {
        let mut rows = div().flex().flex_col().gap_1().pt_1().pb_2();
        for entry in group.display_entries() {
            match entry {
                crate::state::ToolDisplayEntry::Single(item_idx) => {
                    rows = rows.child(render_tool_call_row(
                        block_idx,
                        item_idx,
                        group,
                        reduced_motion,
                        mono_family,
                        tokens,
                        cx,
                    ));
                }
                crate::state::ToolDisplayEntry::ExplorationCluster {
                    start_idx,
                    indices,
                    read_count,
                    search_count,
                } => {
                    let cluster_open = group.expanded_exploration_clusters.contains(&start_idx);
                    let mut parts = Vec::new();
                    if read_count > 0 {
                        parts.push(format!(
                            "{read_count} {}",
                            if read_count == 1 {
                                "file read"
                            } else {
                                "files read"
                            }
                        ));
                    }
                    if search_count > 0 {
                        parts.push(format!(
                            "{search_count} {}",
                            if search_count == 1 {
                                "search"
                            } else {
                                "searches"
                            }
                        ));
                    }
                    let label = format!("Explored {} items ({})", indices.len(), parts.join(" · "));
                    rows = rows.child(
                        div()
                            .id(("tool-explore-cluster", block_idx * 10_000 + start_idx))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.state.toggle_exploration_cluster(block_idx, start_idx);
                                cx.notify();
                            }))
                            .child(lucide_icon(
                                if cluster_open {
                                    Icon::ChevronDown
                                } else {
                                    Icon::ChevronRight
                                },
                                12.0,
                                tokens.text_secondary,
                            ))
                            .child(label),
                    );
                    if cluster_open {
                        let mut nested = div().pl_4().flex().flex_col().gap_1();
                        for idx in indices {
                            nested = nested.child(render_tool_call_row(
                                block_idx,
                                idx,
                                group,
                                reduced_motion,
                                mono_family,
                                tokens,
                                cx,
                            ));
                        }
                        rows = rows.child(nested);
                    }
                }
            }
        }
        card = card.child(rows);
    }

    card
}

fn render_trust_banner(
    app: &ZealGuiApp,
    banner: &WorkspaceTrustBanner,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let ws = banner.workspace_root.clone();
    let sha = banner.bundle_sha256.clone();
    let ws_revoke = banner.workspace_root.clone();
    let can_revoke = banner.can_revoke();
    let sha_preview = banner
        .bundle_sha256
        .as_deref()
        .map(|s| s.chars().take(12).collect::<String>());
    let file_paths: Vec<String> = banner.files.iter().map(|f| f.path.clone()).collect();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.warning))
        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .text_xs()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.warning))
                                .child(match sha_preview {
                                    Some(ref p) => format!(
                                        "Untrusted project configuration ({p}…) — Plan mode"
                                    ),
                                    None => {
                                        "Untrusted project configuration — running in Plan mode"
                                            .to_string()
                                    }
                                }),
                        )
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(app.state.shown_name(&banner.workspace_root)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when_some(sha, |el, bundle_sha256| {
                            el.child(
                                div()
                                    .id("trust-workspace-btn")
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(ThemeTokens::color(tokens.accent))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.bg_canvas))
                                    .child("Trust")
                                    .on_click(cx.listener(move |app, _ev, _w, _cx| {
                                        app.send(ClientCommand::TrustWorkspace {
                                            workspace: WorkspaceRef::Path {
                                                workspace_root: ws.clone(),
                                            },
                                            bundle_sha256: bundle_sha256.clone(),
                                        });
                                    })),
                            )
                        })
                        .when(can_revoke, |el| {
                            el.child(
                                div()
                                    .id("revoke-trust-btn")
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Revoke")
                                    .on_click(cx.listener(move |app, _ev, _w, _cx| {
                                        app.send(ClientCommand::RevokeWorkspaceTrust {
                                            workspace: WorkspaceRef::Path {
                                                workspace_root: ws_revoke.clone(),
                                            },
                                        });
                                    })),
                            )
                        }),
                ),
        )
        .when(!file_paths.is_empty(), |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(
                        app.state
                            .shown(&format!("Files: {}", file_paths.join(", "))),
                    ),
            )
        })
        .when(!banner.notices.is_empty(), |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(
                        app.state
                            .shown(&format!("Notices: {}", banner.notices.join(" · "))),
                    ),
            )
        })
}

fn render_permission_card(
    app: &ZealGuiApp,
    approval: &crate::state::PendingApproval,
    queue_len: usize,
    selected_idx: usize,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let view = build_permission_view(
        &approval.tool_name,
        &approval.summary,
        &approval.detail,
        approval.details.as_ref(),
    );
    let cols = app.state.last_permission_inline_cols.max(1);
    let max_inline = app.state.last_permission_max_inline_lines;
    let wrapped = wrapped_permission_lines(approval, cols);
    let detail_budget = if max_inline == 0 {
        0
    } else {
        max_inline.saturating_sub(4).min(8)
    };
    let hidden_count = wrapped.len().saturating_sub(detail_budget);
    let visible_lines: Vec<String> = wrapped.into_iter().take(detail_budget).collect();
    let inline_summary_limit = if max_inline == 0 { 1 } else { 3 };
    let inline_scope_limit = if max_inline == 0 { 1 } else { 3 };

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

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded(px(radius::PANE))
        .border_1()
        .border_color(ThemeTokens::color(tokens.accent))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .child(lucide_icon(Icon::Shield, 14.0, tokens.accent_text))
                        .when_some(view.mcp_badge.clone(), |el, badge| {
                            el.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens.accent_text))
                                    .child(badge),
                            )
                        })
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.accent_text))
                                .truncate()
                                .child(format!("Permission required: {}", view.tool_label)),
                        ),
                )
                .when(queue_len > 1, |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("perm-card-prev")
                                    .cursor_pointer()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child("<")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.select_prev_approval();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(format!("{} of {queue_len}", selected_idx + 1)),
                            )
                            .child(
                                div()
                                    .id("perm-card-next")
                                    .cursor_pointer()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(">")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.select_next_approval();
                                        cx.notify();
                                    })),
                            ),
                    )
                }),
        )
        .children(
            view.summary_lines
                .iter()
                .filter(|l| !l.is_empty())
                .take(inline_summary_limit)
                .map(|line| {
                    div()
                        .text_sm()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .truncate()
                        .child(line.clone())
                }),
        )
        .when_some(view.warning.clone(), |el, warning| {
            el.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ThemeTokens::color(tokens.danger))
                    .truncate()
                    .child(warning),
            )
        })
        .child(
            div().flex().flex_col().gap_0p5().children(
                view.scope_lines
                    .iter()
                    .take(inline_scope_limit)
                    .map(|line| {
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .truncate()
                            .child(line.clone())
                    }),
            ),
        )
        .when(!visible_lines.is_empty(), |el| {
            el.child(
                div()
                    .p_2()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.bg_code))
                    .font_family(mono_family)
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .children(visible_lines.into_iter().map(|line| {
                        div().min_w_0().child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line
                        })
                    })),
            )
        })
        .when(hidden_count > 0 || max_inline == 0, |el| {
            let msg = if max_inline == 0 {
                "Window too short to preview inline — Review full request to approve".to_string()
            } else {
                format!("{hidden_count} more lines hidden — Review full request to approve")
            };
            el.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.accent_text))
                    .child(msg),
            )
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
                        .gap_2()
                        .child(
                            div()
                                .id("perm-inspect")
                                .cursor_pointer()
                                .px_3()
                                .py_1()
                                .rounded(px(radius::CONTROL))
                                .bg(ThemeTokens::color(if !can_once {
                                    tokens.accent
                                } else {
                                    tokens.surface_button_secondary
                                }))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(if !can_once {
                                    tokens.bg_canvas
                                } else {
                                    tokens.text_primary
                                }))
                                .child(if !can_once {
                                    "Review full request"
                                } else {
                                    "Inspect"
                                })
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.open_permission_review(cx);
                                })),
                        )
                        .child(
                            div()
                                .id("perm-allow-once")
                                .px_3()
                                .py_1()
                                .rounded(px(radius::CONTROL))
                                .text_xs()
                                .when(can_once, |btn| {
                                    btn.cursor_pointer()
                                        .bg(ThemeTokens::color(tokens.accent))
                                        .text_color(ThemeTokens::color(tokens.bg_canvas))
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            app.approve_pending_permission(
                                                &req_once,
                                                PermissionScope::Once,
                                                cx,
                                            );
                                        }))
                                })
                                .when(!can_once, |btn| {
                                    btn.bg(ThemeTokens::color(tokens.surface_subtle))
                                        .text_color(ThemeTokens::color(tokens.text_muted))
                                })
                                .child("Allow once"),
                        )
                        .when(allows_session, |row| {
                            row.child(
                                div()
                                    .id("perm-allow-session")
                                    .px_3()
                                    .py_1()
                                    .rounded(px(radius::CONTROL))
                                    .text_xs()
                                    .when(can_session, |btn| {
                                        btn.cursor_pointer()
                                            .bg(ThemeTokens::color(tokens.surface_button_secondary))
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                app.approve_pending_permission(
                                                    &req_session,
                                                    PermissionScope::Session,
                                                    cx,
                                                );
                                            }))
                                    })
                                    .when(!can_session, |btn| {
                                        btn.bg(ThemeTokens::color(tokens.surface_subtle))
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                    })
                                    .child("Allow session"),
                            )
                        }),
                )
                .child(
                    div()
                        .id("perm-deny")
                        .cursor_pointer()
                        .px_3()
                        .py_1()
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
        )
}

/// An actionable pull request lookup failure. Nothing shows while lookups succeed.
fn render_pull_notice(msg: String, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .px_3()
        .py_1p5()
        .rounded_md()
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .text_xs()
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(msg)
}

pub(super) fn pull_outcome_message(outcome: &PullLookupOutcome) -> Option<String> {
    match outcome {
        PullLookupOutcome::Ok => None,
        PullLookupOutcome::Offline => Some(
            "Offline or GitHub unreachable. Saved links stay usable; retry when connected."
                .to_string(),
        ),
        PullLookupOutcome::Unauthenticated => Some(
            "GitHub credentials missing or rejected. Update the GitHub secret in Settings."
                .to_string(),
        ),
        PullLookupOutcome::RateLimited { retry_after_secs } => Some(match retry_after_secs {
            Some(secs) => format!("GitHub rate limit reached. Try again in {secs}s."),
            None => "GitHub rate limit reached. Try again shortly.".to_string(),
        }),
        PullLookupOutcome::UnsupportedTool => Some(
            "The enabled GitHub integration does not advertise required read-only PR tools."
                .to_string(),
        ),
        PullLookupOutcome::Inaccessible => {
            Some("This pull request could not be accessed with the current account.".to_string())
        }
        PullLookupOutcome::Disabled => {
            Some("GitHub integration is off. Enable the built-in GitHub plugin to refresh metadata.".to_string())
        }
        PullLookupOutcome::NonGitHub => {
            Some("No GitHub origin remote detected for this workspace. Enter a full PR URL to link manually.".to_string())
        }
    }
}

fn render_pull_card(
    idx: usize,
    rec: &PullRecord,
    mono_family: &'static str,
    private: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let key = rec.link.key.clone();
    let url = key.canonical_url();
    let open_url = url.clone();
    let copy_url = url.clone();
    let review_key = key.clone();
    let unlink_key = key.clone();

    let (state_label, state_bg, state_fg) = match rec.metadata.as_ref().map(|m| m.state) {
        Some(PullState::Open) => ("Open", tokens.status_ready_bg, tokens.status_ready_text),
        Some(PullState::Merged) => ("Merged", tokens.accent_soft, tokens.accent_text),
        Some(PullState::Closed) => ("Closed", tokens.status_danger_bg, tokens.danger),
        Some(PullState::Draft) => ("Draft", tokens.surface_subtle, tokens.text_secondary),
        None => ("Unverified", tokens.surface_subtle, tokens.text_secondary),
    };

    // Never show green when CI state is unknown or unavailable.
    let (checks_label, checks_fg) = match rec.metadata.as_ref().map(|m| m.checks) {
        Some(PullChecksState::Passed) => ("CI passed", tokens.status_ready_text),
        Some(PullChecksState::Failed) => ("CI failed", tokens.danger),
        Some(PullChecksState::Pending) => ("CI pending", tokens.warning),
        Some(PullChecksState::Unavailable) | None => ("Checks unavailable", tokens.text_secondary),
    };

    let mut card = div()
        .id(("chat-pr-card", idx))
        .rounded_lg()
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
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
                                .font_family(mono_family)
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if private {
                                    crate::privacy::HIDDEN.to_string()
                                } else {
                                    format!("{}/{}", key.owner, key.repo)
                                }),
                        )
                        .child(
                            div()
                                .font_family(mono_family)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("#{}", key.number)),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(state_bg))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(state_fg))
                                .child(state_label),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(checks_fg))
                        .child(checks_label),
                ),
        );

    if let Some(meta) = &rec.metadata {
        card = card.child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(meta.title.clone()),
        );
        if !meta.head_branch.is_empty() || !meta.base_branch.is_empty() {
            card = card.child(
                div()
                    .font_family(mono_family)
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!("{} → {}", meta.head_branch, meta.base_branch)),
            );
        }
        let status_note = if meta.stale {
            format!("Stale · last checked at unix {}", meta.checked_at_unix)
        } else {
            format!("Checked at unix {}", meta.checked_at_unix)
        };
        card = card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(if meta.stale {
                    tokens.warning
                } else {
                    tokens.text_secondary
                }))
                .child(status_note),
        );
    }

    if let Some(outcome) = &rec.outcome
        && let Some(msg) = pull_outcome_message(outcome)
    {
        card = card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(msg),
        );
    }

    card.child(
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .id(("pr-review", idx))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.accent_soft))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.accent))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.accent_text))
                    .child("Review")
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.open_pull_review(review_key.clone(), cx);
                    })),
            )
            .child(
                div()
                    .id(("pr-open", idx))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child("Open PR")
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.open_web_link(&open_url, cx);
                    })),
            )
            .child(
                div()
                    .id(("pr-copy", idx))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Copy link")
                    .on_click(cx.listener(move |_app, _ev, _w, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                    })),
            )
            .child(
                div()
                    .id(("pr-refresh", idx))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Refresh")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        let cmd = app.state.request_pulls(true);
                        app.send(cmd);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id(("pr-unlink", idx))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Unlink")
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        if let Some(cmd) = app.state.unlink_pull(unlink_key.clone()) {
                            app.send(cmd);
                        }
                        cx.notify();
                    })),
            ),
    )
}

fn render_pull_suggestion(
    idx: usize,
    suggestion: &PullSuggestion,
    mono_family: &'static str,
    private: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let confirm_key = suggestion.key.clone();
    div()
        .id(("chat-pr-suggestion", idx))
        .rounded_lg()
        .bg(ThemeTokens::color(tokens.surface_raised))
        .border_1()
        .border_color(ThemeTokens::color(tokens.accent))
        .p_3()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.accent_text))
                        .child("Suggested PR for current branch (confirm to link)"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .font_family(mono_family)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(if private {
                                    format!("#{}", suggestion.key.number)
                                } else {
                                    format!(
                                        "{}/{} #{}",
                                        suggestion.key.owner,
                                        suggestion.key.repo,
                                        suggestion.key.number
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(suggestion.title.clone()),
                        ),
                )
                .child(
                    div()
                        .font_family(mono_family)
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!(
                            "{} → {}",
                            suggestion.head_branch, suggestion.base_branch
                        )),
                ),
        )
        .child(
            div()
                .id(("pr-suggestion-confirm", idx))
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.accent))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.surface_chrome))
                .child("Link")
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    if let Some(cmd) = app.state.confirm_pull_suggestion(confirm_key.clone()) {
                        app.send(cmd);
                    }
                    cx.notify();
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        THINKING_PREVIEW_MAX_CHARS, USER_BUBBLE_MAX_WIDTH, build_thinking_row_presentation,
        compute_reveal_scroll_offset, format_thinking_detail, user_bubble_max_width,
    };

    #[test]
    fn user_bubble_max_width_scales_and_clamps() {
        assert!((user_bubble_max_width(457.0) - 407.0).abs() < 0.01);
        assert_eq!(user_bubble_max_width(1200.0), USER_BUBBLE_MAX_WIDTH);
        assert!((user_bubble_max_width(80.0) - 30.0).abs() < 0.01);
        assert_eq!(user_bubble_max_width(30.0), 0.0);
        assert_eq!(user_bubble_max_width(0.0), USER_BUBBLE_MAX_WIDTH);
        assert_eq!(user_bubble_max_width(-10.0), USER_BUBBLE_MAX_WIDTH);
        assert_eq!(user_bubble_max_width(f32::NAN), USER_BUBBLE_MAX_WIDTH);
        assert_eq!(user_bubble_max_width(f32::INFINITY), USER_BUBBLE_MAX_WIDTH);
    }

    #[test]
    fn thinking_row_bounds_long_single_line_and_hides_char_count() {
        let long = "x".repeat(2000);

        let streaming = build_thinking_row_presentation(&long, true, Some(7), false)
            .expect("non-empty thinking produces a row");
        assert_eq!(streaming.status_label, "Thinking");
        assert_eq!(streaming.timer_label.as_deref(), Some("7s"));
        assert!(streaming.has_detail);
        let streaming_preview = streaming.preview.expect("preview present");
        assert!(streaming_preview.starts_with('…'));
        assert!(!streaming_preview.contains('\n'));
        assert!(streaming_preview.chars().count() <= THINKING_PREVIEW_MAX_CHARS);
        assert!(!streaming_preview.contains("chars"));
        assert!(!streaming_preview.contains("2000"));

        let reduced = build_thinking_row_presentation(&long, true, Some(7), true)
            .expect("non-empty thinking produces a row");
        assert_eq!(reduced.status_label, "Thinking");
        assert_eq!(reduced.timer_label, None);
        assert_eq!(reduced.preview.as_deref(), Some(streaming_preview.as_str()));

        let completed = build_thinking_row_presentation(&long, false, Some(7), false)
            .expect("completed thinking produces a row");
        assert_eq!(completed.status_label, "Thought");
        assert_eq!(completed.timer_label.as_deref(), Some("7s"));
        assert_eq!(
            completed.preview.as_deref(),
            Some(streaming_preview.as_str())
        );
    }

    #[test]
    fn thinking_row_multiline_uses_latest_non_empty_line_and_preserves_detail() {
        let raw = "\n   \n  First   check  \u{202E}here  \r\nSecond\tline\u{0007}\nThird line";

        let streaming = build_thinking_row_presentation(raw, true, Some(0), false)
            .expect("multiline thinking produces a row");
        assert_eq!(streaming.status_label, "Thinking");
        assert_eq!(streaming.timer_label.as_deref(), Some("0s"));
        assert_eq!(streaming.preview.as_deref(), Some("…Third line"));

        let completed = build_thinking_row_presentation(raw, false, Some(12), false)
            .expect("completed multiline thinking produces a row");
        assert_eq!(completed.status_label, "Thought");
        assert_eq!(completed.timer_label.as_deref(), Some("12s"));
        assert_eq!(completed.preview.as_deref(), Some("…Third line"));

        let detail = format_thinking_detail(raw);
        assert!(detail.contains("First   check  here  \nSecond\tline\nThird line"));
        assert!(!detail.contains('\u{202E}'));
        assert!(!detail.contains('\u{0007}'));
    }

    #[test]
    fn thinking_row_omits_empty_whitespace_and_control_only_text() {
        for empty in ["", "   ", "\n\t\r\n", "\u{202E}\u{0007}"] {
            assert_eq!(
                build_thinking_row_presentation(empty, true, Some(3), false),
                None
            );
            assert_eq!(
                build_thinking_row_presentation(empty, false, None, false),
                None
            );
        }
    }

    #[test]
    fn thinking_row_exact_limit_multiline_stays_within_bound() {
        let first = "a".repeat(THINKING_PREVIEW_MAX_CHARS);
        let text = format!("first line\n{first}");
        let pres = build_thinking_row_presentation(&text, false, None, false)
            .expect("multiline exact-limit thinking produces a row");
        let preview = pres.preview.expect("preview present");
        assert!(preview.starts_with('…'));
        assert_eq!(preview.chars().count(), THINKING_PREVIEW_MAX_CHARS);
    }

    #[test]
    fn reveal_scroll_offset_brings_target_into_view_and_clamps() {
        // Target above viewport scrolls up (offset moves closer to 0.0).
        let up = compute_reveal_scroll_offset(-1500.0, 2000.0, 100.0, 500.0, -300.0, 60.0);
        assert_eq!(up, -1010.0);

        // Target below viewport scrolls down (offset becomes more negative).
        let down = compute_reveal_scroll_offset(-200.0, 2000.0, 100.0, 500.0, 800.0, 60.0);
        assert_eq!(down, -810.0);

        // Tall target aligns near top margin instead of centering past the start.
        let tall = compute_reveal_scroll_offset(-500.0, 2000.0, 100.0, 500.0, 600.0, 450.0);
        assert_eq!(tall, -968.0);

        // Clamps to top (0.0) and bottom (-max_offset).
        assert_eq!(
            compute_reveal_scroll_offset(-10.0, 2000.0, 100.0, 500.0, 20.0, 60.0),
            0.0
        );
        assert_eq!(
            compute_reveal_scroll_offset(-1950.0, 2000.0, 100.0, 500.0, 600.0, 60.0),
            -2000.0
        );

        // Non-scrollable transcript stays at 0.0.
        assert_eq!(
            compute_reveal_scroll_offset(0.0, 0.0, 100.0, 500.0, 250.0, 60.0),
            0.0
        );
    }

    #[test]
    fn stopped_turn_composes_single_row_and_skips_empty_assistant() {
        use super::{
            is_empty_assistant_block, paired_stopped_recovery_for_summary,
            paired_stopped_summary_for_recovery, stopped_row_detail,
        };
        use crate::state::{ChatBlock, RecoveryBlock, TurnSummaryBlock};
        use zeal_protocol::{
            TurnChangesSummary, TurnFailureKind, TurnOutcome, TurnSummary, TurnUsageSummary,
        };

        let make_summary =
            |turn_seq, outcome, elapsed_ms, checkpoint_id: Option<&str>| TurnSummaryBlock {
                summary: TurnSummary {
                    turn_seq,
                    outcome,
                    reason: None,
                    models: vec!["claude".into()],
                    elapsed_ms,
                    usage: TurnUsageSummary::default(),
                    checks: Vec::new(),
                    changes: TurnChangesSummary::empty_turn_delta(),
                    mutating_tool_calls: 0,
                    checkpoint_id: checkpoint_id.map(str::to_string),
                    pre_shell_checkpoint_ids: Vec::new(),
                    checkpoint_failed: None,
                    pull_requests: Vec::new(),
                },
                expanded: false,
                work_expanded: false,
            };
        let make_recovery =
            |turn_seq, kind, reason: &str, has_partial_output, had_side_effects| RecoveryBlock {
                turn_seq,
                kind,
                reason: reason.to_string(),
                hint: Some("Retry when you are ready.".to_string()),
                reset_at_unix: None,
                has_partial_output,
                had_side_effects,
                ambiguous_tools: false,
                affected_tools: if had_side_effects {
                    vec!["write_file".into()]
                } else {
                    Vec::new()
                },
                details_expanded: false,
            };

        // Paired user-stop (pre-output, mid-answer, or after tools) merges into one row.
        let summary_1 = make_summary(1, TurnOutcome::Cancelled, Some(2_400), Some("cp-1"));
        let blocks = vec![
            ChatBlock::User("hi".into()),
            ChatBlock::TurnSummary(Box::new(summary_1.clone())),
            ChatBlock::Recovery(Box::new(make_recovery(
                1,
                TurnFailureKind::Interrupted,
                "You stopped this response.",
                true,
                false,
            ))),
        ];
        assert!(paired_stopped_recovery_for_summary(&blocks, 1, &summary_1).is_some());
        let paired = paired_stopped_summary_for_recovery(&blocks, 2, 1)
            .expect("recovery should pair with preceding cancelled summary");
        assert_eq!(paired.summary.elapsed_ms, Some(2_400));
        assert_eq!(paired.summary.checkpoint_id.as_deref(), Some("cp-1"));

        // Mismatched turn_seq, DaemonRestarted, or Failed must stay distinct.
        let mismatch_summary = make_summary(1, TurnOutcome::Cancelled, Some(500), None);
        let mismatched = vec![
            ChatBlock::TurnSummary(Box::new(mismatch_summary.clone())),
            ChatBlock::Recovery(Box::new(make_recovery(
                2,
                TurnFailureKind::Interrupted,
                "You stopped this response.",
                false,
                false,
            ))),
        ];
        assert!(paired_stopped_recovery_for_summary(&mismatched, 0, &mismatch_summary).is_none());
        assert!(paired_stopped_summary_for_recovery(&mismatched, 1, 2).is_none());

        let restart_summary = make_summary(3, TurnOutcome::Interrupted, Some(900), None);
        let restarted = vec![
            ChatBlock::TurnSummary(Box::new(restart_summary.clone())),
            ChatBlock::Recovery(Box::new(make_recovery(
                3,
                TurnFailureKind::DaemonRestarted,
                "Zeal stopped while this response was in progress.",
                false,
                false,
            ))),
        ];
        assert!(paired_stopped_recovery_for_summary(&restarted, 0, &restart_summary).is_none());
        assert!(paired_stopped_summary_for_recovery(&restarted, 1, 3).is_none());

        // Generic boilerplate reason is suppressed; specific queued-turn reason stays visible.
        assert_eq!(stopped_row_detail("You stopped this response."), None);
        assert_eq!(
            stopped_row_detail("Stopped before this message was sent to the agent."),
            Some("Stopped before this message was sent to the agent.".to_string())
        );

        // Empty finished assistant block is skipped; partial or streaming content is kept.
        assert!(is_empty_assistant_block("", "  \n\t ", false));
        assert!(!is_empty_assistant_block("", "", true));
        assert!(!is_empty_assistant_block("thought", "", false));
        assert!(!is_empty_assistant_block("", "partial", false));
    }
}
