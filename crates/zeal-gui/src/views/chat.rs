//! Centered ~720px streaming chat canvas with styled Markdown, auto-folding
//! tool activity groups, inline permission queue, and Workspace Trust banner.

use crate::icons::{Icon, lucide_icon};
use crate::markdown::{InlineSpan, MarkdownBlock, parse_streaming_markdown};
use crate::state::{ChatBlock, ToolActivityGroup, WorkspaceTrustBanner, wrapped_permission_lines};
use crate::theme::{ThemeTokens, radius};
use crate::views::{ZealGuiApp, composer};
use gpui::{
    ClipboardItem, Context, FontStyle, FontWeight, HighlightStyle, IntoElement, MouseButton,
    ParentElement, Styled, StyledText, div, prelude::*, px,
};
use std::ops::Range;
use std::time::Instant;
use zeal_protocol::permission::build_permission_view;
use zeal_protocol::{
    ClientCommand, PermissionScope, PullChecksState, PullLookupOutcome, PullRecord, PullState,
    PullSuggestion, WorkspaceRef,
};

pub(crate) fn render_chat_canvas(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let compact = app.state.appearance.density.is_compact();
    let mono_family = app.state.appearance.mono_font_family();

    let mut column = div()
        .w_full()
        .max_w(px(720.0))
        .flex()
        .flex_col()
        .gap(px(if compact { 8.0 } else { 16.0 }))
        .py(px(if compact { 12.0 } else { 24.0 }));

    if let Some(banner) = app
        .state
        .trust_banner
        .as_ref()
        .filter(|b| b.is_restricted())
    {
        column = column.child(render_trust_banner(banner, tokens, cx));
    }

    if app.state.active_session_id.is_some() {
        column = column.child(render_pull_controls(app, tokens, cx));
    }

    let mut placed = vec![false; app.state.pulls.len()];
    let first_block_seq = app.state.block_seqs.first().copied().unwrap_or(u64::MAX);
    for (p_idx, rec) in app.state.pulls.iter().enumerate() {
        if rec.link.first_seq < first_block_seq || rec.link.first_seq == 0 {
            placed[p_idx] = true;
            column = column.child(render_pull_card(p_idx, rec, mono_family, tokens, cx));
        }
    }

    for (idx, block) in app.state.blocks.iter().enumerate() {
        let this_seq = app.state.block_seqs.get(idx).copied().unwrap_or(0);
        let menu_open = app
            .state
            .message_menu
            .as_ref()
            .is_some_and(|(s, _)| *s == this_seq);
        column = column.child(match block {
            ChatBlock::User(text) => {
                let msg_text = text.clone();
                let menu_text = text.clone();
                div()
                    .id(("chat-msg-user", idx))
                    .relative()
                    .group(format!("msg-grp-{idx}"))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.state.message_menu = Some((this_seq, msg_text.clone()));
                            cx.notify();
                        }),
                    )
                    .child(render_user_bubble(text, tokens))
                    .child(
                        div().w_full().flex().justify_end().child(
                            div()
                                .id(("msg-actions-btn", idx))
                                .cursor_pointer()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(crate::theme::radius::TRIGGER))
                                .opacity(if menu_open { 1.0 } else { 0.0 })
                                .group_hover(format!("msg-grp-{idx}"), |s| s.opacity(1.0))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child("Open in Side Chat")
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    app.state
                                        .open_side_from_message(this_seq, Some(menu_text.clone()));
                                    cx.notify();
                                })),
                        ),
                    )
                    .when(menu_open, |el| {
                        el.child(render_message_actions_popover(
                            this_seq,
                            text.clone(),
                            tokens,
                            cx,
                        ))
                    })
                    .into_any_element()
            }
            ChatBlock::Assistant {
                thinking,
                markdown,
                streaming,
            } => {
                let msg_text = markdown.clone();
                let menu_text = markdown.clone();
                div()
                    .id(("chat-msg-assistant", idx))
                    .relative()
                    .group(format!("msg-grp-{idx}"))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.state.message_menu = Some((this_seq, msg_text.clone()));
                            cx.notify();
                        }),
                    )
                    .child(render_assistant_block(
                        thinking,
                        markdown,
                        *streaming,
                        app.state.thinking_started_at,
                        &app.state.appearance,
                        tokens,
                    ))
                    .when(!*streaming && !markdown.trim().is_empty(), |el| {
                        el.child(
                            div().flex().items_center().child(
                                div()
                                    .id(("msg-actions-btn", idx))
                                    .cursor_pointer()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(crate::theme::radius::TRIGGER))
                                    .opacity(if menu_open { 1.0 } else { 0.0 })
                                    .group_hover(format!("msg-grp-{idx}"), |s| s.opacity(1.0))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Open in Side Chat")
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        cx.stop_propagation();
                                        app.state.open_side_from_message(
                                            this_seq,
                                            Some(menu_text.clone()),
                                        );
                                        cx.notify();
                                    })),
                            ),
                        )
                    })
                    .when(menu_open, |el| {
                        el.child(render_message_actions_popover(
                            this_seq,
                            markdown.clone(),
                            tokens,
                            cx,
                        ))
                    })
                    .into_any_element()
            }
            ChatBlock::ToolGroup(group) => {
                render_tool_group(idx, group, mono_family, tokens, cx).into_any_element()
            }
            ChatBlock::SystemNotice(notice) => div()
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
            ChatBlock::HandoffDivider { from, to, reason } => div()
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
        });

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
                column = column.child(render_pull_card(p_idx, rec, mono_family, tokens, cx));
            }
        }
    }

    for (p_idx, rec) in app.state.pulls.iter().enumerate() {
        if !placed[p_idx] {
            column = column.child(render_pull_card(p_idx, rec, mono_family, tokens, cx));
        }
    }

    for (s_idx, suggestion) in app.state.pull_suggestions.iter().enumerate() {
        column = column.child(render_pull_suggestion(
            s_idx,
            suggestion,
            mono_family,
            tokens,
            cx,
        ));
    }

    let active_approval = app.state.active_pending_approval();

    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("chat-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&app.chat_scroll)
                        .on_scroll_wheel(cx.listener(|app, _ev, _w, cx| {
                            let off = app.chat_scroll.offset();
                            let max = app.chat_scroll.max_offset();
                            app.state
                                .chat_scroll_state
                                .update_from_scroll(f32::from(off.y), f32::from(max.height));
                            cx.notify();
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|app, _ev, _w, cx| {
                                app.state.focus_conversation();
                                cx.notify();
                            }),
                        )
                        .flex()
                        .justify_center()
                        .px_6()
                        .child(column),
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
                                let max = f32::from(app.chat_scroll.max_offset().height).max(0.0);
                                let off = app.chat_scroll.offset();
                                app.chat_scroll.set_offset(gpui::point(off.x, px(-max)));
                                cx.notify();
                            }))
                            .child("Jump to latest"),
                    )
                }),
        )
        // Pinned permission card slot between chat transcript and composer so decisions
        // and Deny remain visible regardless of transcript scroll position or window height.
        .when_some(active_approval, |el, approval| {
            el.child(
                div().w_full().flex().justify_center().px_6().pt_2().child(
                    div()
                        .w_full()
                        .max_w(px(720.0))
                        .min_w_0()
                        .child(render_permission_card(
                            app,
                            approval,
                            app.state.pending_approvals.len(),
                            app.state.selected_approval,
                            mono_family,
                            tokens,
                            cx,
                        )),
                ),
            )
        })
        .child(
            div()
                .w_full()
                .flex()
                .justify_center()
                .px_6()
                .pb_4()
                .pt_2()
                .child(
                    div()
                        .w_full()
                        .max_w(px(720.0))
                        .child(composer::render_composer(app, tokens, cx)),
                ),
        )
}

fn render_message_actions_popover(
    source_seq: u64,
    text: String,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    div()
        .id(("msg-actions-popover", source_seq))
        .absolute()
        .top(px(4.0))
        .right(px(4.0))
        .p_1()
        .rounded(px(crate::theme::radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .shadow_md()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .id(("msg-open-side-chat", source_seq))
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded(px(crate::theme::radius::ROW))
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

fn render_user_bubble(text: &str, tokens: &ThemeTokens) -> impl IntoElement {
    div().w_full().flex().justify_end().child(
        div()
            .max_w(px(560.0))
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

fn render_assistant_block(
    thinking: &str,
    markdown: &str,
    streaming: bool,
    thinking_started_at: Option<Instant>,
    appearance: &crate::theme::GuiAppearance,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let mono_px = appearance.mono_px();
    let mono_family = appearance.mono_font_family();
    let reduced_motion = appearance.reduced_motion;
    let mut container = div().w_full().flex().flex_col().gap_2();
    if !thinking.is_empty() {
        let label = if streaming {
            if reduced_motion {
                format!("Thinking… {thinking}")
            } else {
                let secs = thinking_started_at
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0);
                format!("Thinking… ({secs}s) {thinking}")
            }
        } else {
            let first_line = thinking.lines().next().unwrap_or(thinking);
            let chars = thinking.chars().count();
            if chars > 120 {
                format!("Thought ({chars} chars): {first_line}…")
            } else {
                format!("Thought: {first_line}")
            }
        };
        container = container.child(
            div()
                .px_3()
                .py_1p5()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.bg_surface))
                .border_l_2()
                .border_color(ThemeTokens::color(tokens.accent))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(label),
        );
    }

    for block in parse_streaming_markdown(markdown) {
        container = container.child(render_markdown_block(&block, mono_px, mono_family, tokens));
    }
    container
}

fn render_markdown_block(
    block: &MarkdownBlock,
    mono_px: f32,
    mono_family: &'static str,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    match block {
        MarkdownBlock::Heading { level, spans } => {
            let el = div()
                .font_weight(FontWeight::BOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(styled_inline_text(spans, tokens));
            if *level <= 1 {
                el.text_lg().into_any_element()
            } else {
                el.text_base().into_any_element()
            }
        }
        MarkdownBlock::Paragraph(spans) => div()
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(styled_inline_text(spans, tokens))
            .into_any_element(),
        MarkdownBlock::BulletItem(spans) => div()
            .flex()
            .gap_2()
            .pl_2()
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child("•")
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(styled_inline_text(spans, tokens)),
            )
            .into_any_element(),
        MarkdownBlock::NumberedItem { number, spans } => div()
            .flex()
            .gap_2()
            .pl_2()
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child(format!("{number}."))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(styled_inline_text(spans, tokens)),
            )
            .into_any_element(),
        MarkdownBlock::Blockquote(spans) => div()
            .pl_3()
            .py_1()
            .border_l_2()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .text_sm()
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child(styled_inline_text(spans, tokens))
            .into_any_element(),
        MarkdownBlock::HorizontalRule => div().w_full().h(px(12.0)).into_any_element(),
        MarkdownBlock::CodeBlock { lang, code, closed } => div()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .bg(ThemeTokens::color(tokens.bg_code))
            .overflow_hidden()
            .child(
                div()
                    .px_3()
                    .pt_1p5()
                    .pb_1()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(match (lang.as_deref(), *closed) {
                        (Some(l), true) => l.to_string(),
                        (Some(l), false) => format!("{l} (streaming…)"),
                        (None, true) => "code".to_string(),
                        (None, false) => "code (streaming…)".to_string(),
                    }),
            )
            .child(
                div()
                    .p_3()
                    .font_family(mono_family)
                    .text_size(px(mono_px))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(code.clone()),
            )
            .into_any_element(),
    }
}

fn styled_inline_text(spans: &[InlineSpan], tokens: &ThemeTokens) -> StyledText {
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
    item: &crate::state::ToolActivityItem,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let (status_icon, status_color, status_text) = tool_status_visual(item.status, tokens);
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

    let mut container = div().flex().flex_col().gap_1().child(
        div()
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
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(ThemeTokens::color(tokens.bg_pill))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(item.kind.badge_label()),
            )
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
            }),
    );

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
            .ml_4()
            .p_2()
            .rounded_md()
            .bg(ThemeTokens::color(tokens.bg_code))
            .flex()
            .flex_col()
            .gap_1p5()
            .text_xs()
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
                            .text_color(ThemeTokens::color(status_color))
                            .child(lucide_icon(status_icon, 12.0, status_color))
                            .child(status_text),
                    )
                    .when_some(item.formatted_duration(), |el, dur| {
                        el.child(
                            div()
                                .font_family(mono_family)
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(dur),
                        )
                    }),
            );

        if !item.target.is_empty() {
            detail_box = detail_box.child(
                div()
                    .font_family(mono_family)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(item.detail.clone().unwrap_or_else(|| item.target.clone())),
            );
        } else if let Some(detail) = &item.detail {
            detail_box = detail_box.child(
                div()
                    .font_family(mono_family)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(detail.clone()),
            );
        }

        if let Some(summary) = &item.result_summary {
            detail_box = detail_box.child(
                div()
                    .text_color(ThemeTokens::color(if item.is_error() {
                        status_color
                    } else {
                        tokens.text_secondary
                    }))
                    .child(summary.clone()),
            );
        }

        if let Some(out) = visible_output {
            detail_box = detail_box.child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .font_family(mono_family)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(out),
            );
        }

        if show_truncation_bar {
            let can_request_more = has_local_more || (item.has_more_output && !item.loading_more);
            let btn_label = if item.loading_more {
                "Loading…"
            } else if has_local_more {
                "Show more"
            } else {
                "Load more output"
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
                                .child(btn_label),
                        )
                    }),
            );
        }

        container = container.child(detail_box);
    }

    container
}

fn render_tool_group(
    block_idx: usize,
    group: &ToolActivityGroup,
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

    let mut card = div()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .child(
            div()
                .id(("tool-group-header", block_idx))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .text_xs()
                .text_color(ThemeTokens::color(header_text_color))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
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
        let mut rows = div().flex().flex_col().gap_1().px_2().pt_1().pb_2();
        for entry in group.display_entries() {
            match entry {
                crate::state::ToolDisplayEntry::Single(item_idx) => {
                    rows = rows.child(render_tool_call_row(
                        block_idx,
                        item_idx,
                        &group.items[item_idx],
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
                                &group.items[idx],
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
                                .child(banner.workspace_root.clone()),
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
                    .child(format!("Files: {}", file_paths.join(", "))),
            )
        })
        .when(!banner.notices.is_empty(), |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(format!("Notices: {}", banner.notices.join(" · "))),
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

fn pull_outcome_message(outcome: &PullLookupOutcome) -> Option<String> {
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

fn render_pull_controls(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let discovery_enabled = app.state.pull_discovery_enabled;
    let can_confirm = app.state.link_pr_preview.is_some();

    let mut container = div().id("chat-pull-controls").flex().flex_col().gap_2();

    let mut bar = div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(
            div()
                .id("chat-link-pr-trigger")
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.surface_button_secondary))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Link PR")
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    if app.state.link_pr_open {
                        app.state.close_link_pr();
                    } else {
                        app.state.open_link_pr();
                    }
                    cx.notify();
                })),
        )
        .child(
            div()
                .id("chat-pull-discovery-toggle")
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(ThemeTokens::color(if discovery_enabled {
                    tokens.accent_soft
                } else {
                    tokens.surface_button_secondary
                }))
                .border_1()
                .border_color(ThemeTokens::color(if discovery_enabled {
                    tokens.accent
                } else {
                    tokens.border_subtle
                }))
                .text_xs()
                .text_color(ThemeTokens::color(if discovery_enabled {
                    tokens.accent_text
                } else {
                    tokens.text_secondary
                }))
                .child(if discovery_enabled {
                    "Branch discovery: On"
                } else {
                    "Enable branch discovery"
                })
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    if let Some(cmd) = app.state.set_pull_discovery_command(!discovery_enabled) {
                        app.send(cmd);
                        let req = app.state.request_pulls(false);
                        app.send(req);
                    }
                    cx.notify();
                })),
        );

    if !app.state.pulls.is_empty() || discovery_enabled {
        bar = bar.child(
            div()
                .id("chat-pull-refresh-all")
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("Refresh PRs")
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    let cmd = app.state.request_pulls(true);
                    app.send(cmd);
                    cx.notify();
                })),
        );
    }

    container = container.child(bar);

    if !discovery_enabled && !app.state.link_pr_open {
        container = container.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("Enabling branch discovery sends this repository and active branch name to GitHub (read-only)."),
        );
    }

    if let Some(outcome) = &app.state.pull_discovery_outcome
        && let Some(msg) = pull_outcome_message(outcome)
    {
        container = container.child(
            div()
                .px_3()
                .py_1p5()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.surface_raised))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(msg),
        );
    }

    if app.state.link_pr_open {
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
            .id("chat-link-pr-form")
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
                    .child("Link GitHub pull request"),
            )
            .child(
                div()
                    .id("chat-link-pr-input")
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
                        "Preview: {}/{} #{}",
                        preview.owner, preview.repo, preview.number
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
                        .id("chat-link-pr-confirm")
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
                        .id("chat-link-pr-cancel")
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
        container = container.child(form);
    }

    container
}

fn render_pull_card(
    idx: usize,
    rec: &PullRecord,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let key = rec.link.key.clone();
    let url = key.canonical_url();
    let open_url = url.clone();
    let copy_url = url.clone();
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
                                .child(format!("{}/{}", key.owner, key.repo)),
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
                    .id(("pr-open", idx))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child("Open PR")
                    .on_click(cx.listener(move |_app, _ev, _w, cx| {
                        cx.open_url(&open_url);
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
                                .child(format!(
                                    "{}/{} #{}",
                                    suggestion.key.owner,
                                    suggestion.key.repo,
                                    suggestion.key.number
                                )),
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
