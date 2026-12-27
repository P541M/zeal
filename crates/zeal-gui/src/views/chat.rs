//! Centered ~720px streaming chat canvas with styled Markdown, auto-folding
//! tool activity groups, inline permission queue, and Workspace Trust banner.

use crate::icons::{Icon, lucide_icon};
use crate::markdown::{InlineSpan, MarkdownBlock, parse_streaming_markdown};
use crate::state::{ChatBlock, ToolActivityGroup, WorkspaceTrustBanner};
use crate::theme::ThemeTokens;
use crate::views::{ZealGuiApp, composer};
use gpui::{
    Context, FontStyle, FontWeight, HighlightStyle, IntoElement, MouseButton, ParentElement,
    Styled, StyledText, div, prelude::*, px,
};
use std::ops::Range;
use std::time::Instant;
use zeal_protocol::{ClientCommand, PermissionScope, WorkspaceRef};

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

    for (idx, block) in app.state.blocks.iter().enumerate() {
        column = column.child(match block {
            ChatBlock::User(text) => render_user_bubble(text, tokens).into_any_element(),
            ChatBlock::Assistant {
                thinking,
                markdown,
                streaming,
            } => render_assistant_block(
                thinking,
                markdown,
                *streaming,
                app.state.thinking_started_at,
                &app.state.appearance,
                tokens,
            )
            .into_any_element(),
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
    }

    if let Some(approval) = app.state.pending_approvals.front() {
        column = column.child(render_permission_card(
            approval,
            app.state.pending_approvals.len(),
            mono_family,
            tokens,
            cx,
        ));
    }

    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            div()
                .id("chat-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&app.chat_scroll)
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
    let header_color = if group.has_error() {
        tokens.danger
    } else {
        tokens.text_secondary
    };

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
                .text_color(ThemeTokens::color(header_color))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.toggle_tool_group(block_idx);
                    cx.notify();
                }))
                .child(lucide_icon(chevron_icon, 13.0, header_color))
                .child(group.summary_label()),
        );

    if group.expanded {
        let mut rows = div().flex().flex_col().gap_1().px_3().pt_1().pb_2();
        for item in &group.items {
            let output_preview = if item.output.trim().is_empty() {
                None
            } else {
                let preview: String = item.output.lines().take(6).collect::<Vec<_>>().join("\n");
                Some(preview)
            };
            rows = rows.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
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
                                    .text_color(ThemeTokens::color(if item.is_error {
                                        tokens.danger
                                    } else {
                                        tokens.text_primary
                                    }))
                                    .child(format!("{} · {}", item.tool_name, item.summary)),
                            ),
                    )
                    .when_some(output_preview, |el, preview| {
                        el.child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(ThemeTokens::color(tokens.bg_code))
                                .font_family(mono_family)
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(preview),
                        )
                    }),
            );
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
    approval: &crate::state::PendingApproval,
    queue_len: usize,
    mono_family: &'static str,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let req_once = approval.request_id.clone();
    let req_session = approval.request_id.clone();
    let req_deny = approval.request_id.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.accent))
        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_xs()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.accent_text))
                        .child(format!("Permission required: {}", approval.tool_name)),
                )
                .when(queue_len > 1, |el| {
                    el.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!("1 of {queue_len}")),
                    )
                }),
        )
        .child(
            div()
                .text_sm()
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(approval.summary.clone()),
        )
        .when(!approval.detail.is_empty(), |el| {
            el.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_code))
                    .font_family(mono_family)
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(approval.detail.clone()),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("perm-allow-once")
                        .cursor_pointer()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.accent))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.bg_canvas))
                        .child("Allow once")
                        .on_click(cx.listener(move |app, _ev, _w, _cx| {
                            app.send(ClientCommand::ApprovePermission {
                                request_id: req_once.clone(),
                                scope: PermissionScope::Once,
                            });
                        })),
                )
                .child(
                    div()
                        .id("perm-allow-session")
                        .cursor_pointer()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Allow session")
                        .on_click(cx.listener(move |app, _ev, _w, _cx| {
                            app.send(ClientCommand::ApprovePermission {
                                request_id: req_session.clone(),
                                scope: PermissionScope::Session,
                            });
                        })),
                )
                .child(
                    div()
                        .id("perm-deny")
                        .cursor_pointer()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.danger))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.bg_canvas))
                        .child("Deny")
                        .on_click(cx.listener(move |app, _ev, _w, _cx| {
                            app.send(ClientCommand::DenyPermission {
                                request_id: req_deny.clone(),
                                reason: Some("denied in zeal-gui".to_string()),
                            });
                        })),
                ),
        )
}
