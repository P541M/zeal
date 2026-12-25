//! Tabbed Right Pane: Side Chat, Diffs & Worktrees, Files viewer, Checkpoints
//! timeline, and Embedded PTY Terminal.

use crate::actions::{
    InputFocus, PendingConfirmation, sanitize_single_line, sanitize_untrusted_text,
    term_color_packed,
};
use crate::right_pane::RightPaneTab;
use crate::terminal_model::TerminalCell;
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, ScrollDelta, Styled, div, prelude::*, px,
    uniform_list,
};
use zeal_protocol::{
    CheckpointKind, ClientCommand, DiffLineKind, FileDiffStatus, ReviewFinding, ReviewSeverity,
};

const TABS: &[(RightPaneTab, &str)] = &[
    (RightPaneTab::SideChat, "Side"),
    (RightPaneTab::Diffs, "Diffs"),
    (RightPaneTab::Files, "Files"),
    (RightPaneTab::Checkpoints, "History"),
    (RightPaneTab::Terminal, "Term"),
];

pub(crate) fn render_right_pane(
    app: &ZealGuiApp,
    width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let active_tab = app.state.right_pane.active_tab;

    let mut tab_bar = div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1p5()
        .border_b_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface));

    for (idx, &(tab, label)) in TABS.iter().enumerate() {
        let is_active = tab == active_tab;
        tab_bar = tab_bar.child(
            div()
                .id(("right-tab", idx))
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded_md()
                .text_xs()
                .bg(ThemeTokens::color(if is_active {
                    tokens.accent_soft
                } else {
                    tokens.bg_surface
                }))
                .text_color(ThemeTokens::color(if is_active {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                .child(label)
                .on_click(cx.listener(move |app, _ev, window, cx| {
                    app.select_right_tab(tab, window, cx);
                })),
        );
    }

    let body = match active_tab {
        RightPaneTab::SideChat => render_side_chat_tab(app, tokens, cx).into_any_element(),
        RightPaneTab::Diffs => render_diffs_tab(app, tokens, cx).into_any_element(),
        RightPaneTab::Files => render_files_tab(app, tokens, cx).into_any_element(),
        RightPaneTab::Checkpoints => render_checkpoints_tab(app, tokens, cx).into_any_element(),
        RightPaneTab::Terminal => render_terminal_tab(app, tokens, cx).into_any_element(),
    };

    div()
        .id("right-pane")
        .w(px(width))
        .h_full()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .child(tab_bar)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .child(body),
        )
}

fn render_side_chat_tab(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let side = &app.state.right_pane.side_chat;
    let streaming = side.is_streaming();
    let focused = app.state.input_focus == InputFocus::SideChatInput;

    let mut entries_el = div()
        .id("side-chat-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .flex()
        .flex_col()
        .gap_2();

    if side.entries.is_empty() {
        entries_el = entries_el.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .p_2()
                .child("Quick side questions without polluting the main chat context."),
        );
    } else {
        for (idx, entry) in side.entries.iter().enumerate() {
            let q_seq = entry.question_seq;
            let mut card = div()
                .id(("side-entry", idx))
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_lg()
                .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format!("Q: {}", sanitize_untrusted_text(&entry.question))),
                );

            match &entry.answer {
                None => {
                    card = card.child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child("Thinking…"),
                    );
                }
                Some(Ok(ans)) => {
                    card = card
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(sanitize_untrusted_text(ans)),
                        )
                        .child(div().flex().items_center().justify_end().pt_1().child(
                            if entry.promoted {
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
                                    .rounded_md()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.accent))
                                    .child("Promote to Main")
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        if let Some(sid) = app.state.active_session_id.as_deref() {
                                            let cmd = app
                                                .state
                                                .right_pane
                                                .side_chat
                                                .build_promote_command(sid, Some(q_seq));
                                            let _ = app.bridge.send(cmd);
                                            cx.notify();
                                        }
                                    }))
                                    .into_any_element()
                            },
                        ));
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
            entries_el = entries_el.child(card);
        }
    }

    let input_display = if app.state.side_chat_input.is_empty() {
        "Ask a side question… (Enter to send)".to_string()
    } else {
        app.state.side_chat_input.clone()
    };

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(entries_el)
        .child(
            div()
                .p_2()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .id("side-chat-input")
                        .cursor_text()
                        .min_h(px(34.0))
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(ThemeTokens::color(if focused {
                            tokens.accent
                        } else {
                            tokens.border_hairline
                        }))
                        .bg(ThemeTokens::color(tokens.bg_canvas))
                        .text_xs()
                        .text_color(ThemeTokens::color(
                            if app.state.side_chat_input.is_empty() {
                                tokens.text_muted
                            } else {
                                tokens.text_primary
                            },
                        ))
                        .child(input_display)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.input_focus = InputFocus::SideChatInput;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .when(streaming, |row| {
                            row.child(
                                div()
                                    .id("side-cancel-btn")
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.danger))
                                    .child("Cancel")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        if let Some(sid) = app.state.active_session_id.as_deref() {
                                            let cmd = app
                                                .state
                                                .right_pane
                                                .side_chat
                                                .build_cancel_command(sid);
                                            let _ = app.bridge.send(cmd);
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(
                            div()
                                .id("side-send-btn")
                                .cursor_pointer()
                                .px_2p5()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(tokens.accent))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.bg_canvas))
                                .child("Ask")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.submit_side_chat(cx);
                                })),
                        ),
                ),
        )
}

#[derive(Clone)]
enum DiffRow {
    Finding {
        severity: ReviewSeverity,
        text: String,
    },
    FileHeader {
        status: &'static str,
        path: String,
    },
    HunkHeader {
        hunk_id: String,
        header: String,
        accepted: bool,
    },
    Line {
        kind: DiffLineKind,
        text: String,
    },
}

fn render_diffs_tab(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let diffs = &app.state.right_pane.diffs;
    let has_wt = diffs.worktree_id.is_some();
    let accepted_count = diffs
        .files
        .iter()
        .flat_map(|f| f.hunks.iter())
        .filter(|h| diffs.is_hunk_accepted(&h.id))
        .count();
    let has_review = diffs.review.is_some();
    let busy = app.state.action_in_flight;

    let mut rows: Vec<DiffRow> = Vec::new();
    for f in diffs.findings_for_unknown_files() {
        rows.push(DiffRow::Finding {
            severity: f.severity,
            text: format!(
                "{}: {}",
                sanitize_single_line(&f.file),
                sanitize_single_line(&f.comment)
            ),
        });
    }
    for file in &diffs.files {
        let status = match file.status {
            FileDiffStatus::Added => "A",
            FileDiffStatus::Modified => "M",
            FileDiffStatus::Deleted => "D",
        };
        rows.push(DiffRow::FileHeader {
            status,
            path: sanitize_single_line(&file.path),
        });
        for f in diffs.findings_for_file(&file.path) {
            rows.push(DiffRow::Finding {
                severity: f.severity,
                text: sanitize_single_line(&f.comment),
            });
        }
        for hunk in &file.hunks {
            rows.push(DiffRow::HunkHeader {
                hunk_id: hunk.id.clone(),
                header: format!(
                    "@@ -{},{} +{},{} @@",
                    hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
                ),
                accepted: diffs.is_hunk_accepted(&hunk.id),
            });
            let hunk_findings: Vec<&ReviewFinding> = diffs.findings_for_hunk(&file.path, hunk);
            let mut new_line_no = hunk.new_start;
            for line in &hunk.lines {
                let prefix = match line.kind {
                    DiffLineKind::Context => " ",
                    DiffLineKind::Add => "+",
                    DiffLineKind::Remove => "-",
                };
                rows.push(DiffRow::Line {
                    kind: line.kind,
                    text: format!("{prefix}{}", sanitize_single_line(&line.content)),
                });
                if line.kind != DiffLineKind::Remove {
                    for f in hunk_findings
                        .iter()
                        .filter(|f| f.line.map(|n| n as usize) == Some(new_line_no))
                    {
                        rows.push(DiffRow::Finding {
                            severity: f.severity,
                            text: format!("L{new_line_no}: {}", sanitize_single_line(&f.comment)),
                        });
                    }
                    new_line_no += 1;
                }
            }
        }
    }

    let tokens_copy = *tokens;
    let row_count = rows.len();

    let list_el = if !has_wt {
        div()
            .flex_1()
            .p_3()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child("No active worktree for this session. Switch checkout mode to Worktree to isolate edits.")
            .into_any_element()
    } else if row_count == 0 {
        div()
            .flex_1()
            .p_3()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child("No diff changes in this worktree yet.")
            .into_any_element()
    } else {
        uniform_list(
            "diff-lines-list",
            row_count,
            cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|idx| match &rows[idx] {
                        DiffRow::FileHeader { status, path } => div()
                            .id(("diff-file", idx))
                            .h(px(24.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .bg(ThemeTokens::color(tokens_copy.bg_surface_elevated))
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens_copy.text_primary))
                            .truncate()
                            .child(format!("[{status}] {path}"))
                            .into_any_element(),
                        DiffRow::HunkHeader {
                            hunk_id,
                            header,
                            accepted,
                        } => {
                            let hid = hunk_id.clone();
                            let box_lbl = if *accepted { "[x]" } else { "[ ]" };
                            div()
                                .id(("diff-hunk", idx))
                                .cursor_pointer()
                                .h(px(22.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .bg(ThemeTokens::color(tokens_copy.bg_pill))
                                .text_xs()
                                .text_color(ThemeTokens::color(if *accepted {
                                    tokens_copy.accent
                                } else {
                                    tokens_copy.text_muted
                                }))
                                .child(format!("{box_lbl} {header}"))
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.right_pane.diffs.toggle_hunk(&hid);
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
                            div()
                                .id(("diff-line", idx))
                                .h(px(19.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .bg(ThemeTokens::color(tokens_copy.bg_code))
                                .text_xs()
                                .text_color(ThemeTokens::color(color))
                                .truncate()
                                .child(text.clone())
                                .into_any_element()
                        }
                        DiffRow::Finding { severity, text } => {
                            let (tag, color) = match severity {
                                ReviewSeverity::Critical => ("CRITICAL", tokens_copy.danger),
                                ReviewSeverity::Warning => ("WARN", tokens_copy.warning),
                                ReviewSeverity::Info => ("INFO", tokens_copy.accent),
                            };
                            div()
                                .id(("diff-finding", idx))
                                .h(px(22.0))
                                .px_3()
                                .flex()
                                .items_center()
                                .bg(ThemeTokens::color(tokens_copy.bg_surface_elevated))
                                .text_xs()
                                .text_color(ThemeTokens::color(color))
                                .truncate()
                                .child(format!("↳ [{tag}] {text}"))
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

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        // Toolbar
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .p_2()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    action_pill(
                        "diff-refresh",
                        "Refresh",
                        true,
                        tokens.text_secondary,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, window, cx| {
                        app.select_right_tab(RightPaneTab::Diffs, window, cx);
                    })),
                )
                .child(
                    action_pill(
                        "diff-review",
                        "Review",
                        has_wt,
                        tokens.text_secondary,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if let Some(sid) = app.state.active_session_id.as_deref()
                            && let Some(cmd) =
                                app.state.right_pane.diffs.build_request_review_command(sid)
                        {
                            let _ = app.bridge.send(cmd);
                            cx.notify();
                        }
                    })),
                )
                .when(has_review, |bar| {
                    bar.child(
                        action_pill("diff-fix", "Fix Findings", true, tokens.accent, tokens)
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                if let Some(sid) = app.state.active_session_id.as_deref()
                                    && let Some(cmd) = app
                                        .state
                                        .right_pane
                                        .diffs
                                        .build_address_findings_command(sid)
                                {
                                    let _ = app.bridge.send(cmd);
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(
                    action_pill(
                        "diff-merge",
                        if accepted_count > 0 {
                            "Merge Selected"
                        } else {
                            "Select Hunks"
                        },
                        has_wt && accepted_count > 0 && !busy,
                        tokens.success,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        let diffs = &app.state.right_pane.diffs;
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
                    action_pill(
                        "diff-discard",
                        "Discard",
                        has_wt && !busy,
                        tokens.danger,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if let Some(worktree_id) = app.state.right_pane.diffs.worktree_id.clone() {
                            app.state
                                .request_confirmation(PendingConfirmation::DiscardWorktree {
                                    worktree_id,
                                });
                            cx.notify();
                        }
                    })),
                ),
        )
        .when_some(diffs.last_merge_report.clone(), |el, report| {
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
        .child(list_el)
}

fn render_files_tab(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let files = &app.state.right_pane.files;
    let tokens_copy = *tokens;

    let current_dir_label = files
        .current_dir
        .as_deref()
        .map(sanitize_single_line)
        .unwrap_or_else(|| "/".to_string());
    let has_parent = files.current_dir.is_some();

    let entries = files.entries.clone();
    let entry_count = entries.len();

    let tree_el = if entry_count == 0 {
        div()
            .p_2()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child("No files listed")
            .into_any_element()
    } else {
        uniform_list(
            "files-tree-list",
            entry_count,
            cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|idx| {
                        let entry = &entries[idx];
                        let path = entry.path.clone();
                        let is_dir = entry.is_dir;
                        let icon = if is_dir { "▸" } else { "·" };
                        let display = sanitize_single_line(&entry.path);
                        div()
                            .id(("file-entry", idx))
                            .cursor_pointer()
                            .h(px(22.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .hover(|s| s.bg(ThemeTokens::color(tokens_copy.bg_surface_elevated)))
                            .text_xs()
                            .text_color(ThemeTokens::color(if is_dir {
                                tokens_copy.accent
                            } else {
                                tokens_copy.text_primary
                            }))
                            .truncate()
                            .child(format!("{icon} {display}"))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                if let Some(sid) = app.state.active_session_id.clone() {
                                    if is_dir {
                                        app.state.right_pane.files.expect_dir(Some(path.clone()));
                                        let _ =
                                            app.bridge.send(ClientCommand::ListWorkspaceFiles {
                                                session_id: sid,
                                                path: Some(path.clone()),
                                            });
                                    } else {
                                        app.state.right_pane.files.expect_file(path.clone());
                                        let _ = app.bridge.send(ClientCommand::ReadWorkspaceFile {
                                            session_id: sid,
                                            path: path.clone(),
                                            start_line: Some(1),
                                            end_line: Some(800),
                                        });
                                    }
                                    cx.notify();
                                }
                            }))
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .h(px(160.0))
        .w_full()
        .into_any_element()
    };

    let mention_preview = files.format_line_range_mention();
    let open_path = files.open_path.clone();
    let start_line = files.start_line.max(1);
    let selected = files.selected_lines;
    let file_lines: Vec<String> = if open_path.is_some() {
        files.content.lines().map(sanitize_single_line).collect()
    } else {
        Vec::new()
    };
    let line_count = file_lines.len();

    let viewer_el = if let Some(path) = open_path {
        let content_list = uniform_list(
            "file-content-list",
            line_count,
            cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|idx| {
                        let line_no = start_line + idx;
                        let is_sel = selected.is_some_and(|(s, e)| line_no >= s && line_no <= e);
                        let text = file_lines[idx].clone();
                        div()
                            .id(("file-line", idx))
                            .cursor_pointer()
                            .h(px(19.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .bg(ThemeTokens::color(if is_sel {
                                tokens_copy.accent_soft
                            } else {
                                tokens_copy.bg_code
                            }))
                            .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, _w, cx| {
                                if ev.modifiers().shift
                                    && let Some((anchor, _)) =
                                        app.state.right_pane.files.selected_lines
                                {
                                    app.state.right_pane.files.select_lines(anchor, line_no);
                                } else {
                                    app.state.right_pane.files.select_lines(line_no, line_no);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(32.0))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                    .child(format!("{line_no:>4}")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens_copy.text_primary))
                                    .truncate()
                                    .child(text),
                            )
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .w_full();

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .truncate()
                            .child(sanitize_single_line(&path)),
                    )
                    .when_some(mention_preview, |row, mention| {
                        let m_main = mention.clone();
                        let m_side = mention;
                        row.child(
                            div()
                                .id("attach-mention-main")
                                .cursor_pointer()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(ThemeTokens::color(tokens.accent))
                                .text_xs()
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
                                    app.state.input_focus = InputFocus::Composer;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id("attach-mention-side")
                                .cursor_pointer()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(ThemeTokens::color(tokens.bg_pill))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.accent))
                                .child("@Side")
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    if !app.state.side_chat_input.is_empty()
                                        && !app.state.side_chat_input.ends_with(' ')
                                    {
                                        app.state.side_chat_input.push(' ');
                                    }
                                    app.state.side_chat_input.push_str(&m_side);
                                    app.state.side_chat_input.push(' ');
                                    app.state.right_pane.active_tab = RightPaneTab::SideChat;
                                    app.state.input_focus = InputFocus::SideChatInput;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(content_list)
            .into_any_element()
    } else {
        div()
            .flex_1()
            .p_3()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child("Select a file to view (click lines, Shift+click for range).")
            .into_any_element()
    };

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
                .gap_1()
                .px_2()
                .py_1p5()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .when(has_parent, |row| {
                            row.child(
                                action_pill("files-up", "..", true, tokens.text_secondary, tokens)
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        if let Some(sid) = app.state.active_session_id.clone() {
                                            let parent = app
                                                .state
                                                .right_pane
                                                .files
                                                .current_dir
                                                .as_deref()
                                                .and_then(|p| p.rsplit_once('/'))
                                                .map(|(dir, _)| dir.to_string())
                                                .filter(|s| !s.is_empty());
                                            app.state.right_pane.files.expect_dir(parent.clone());
                                            let _ = app.bridge.send(
                                                ClientCommand::ListWorkspaceFiles {
                                                    session_id: sid,
                                                    path: parent,
                                                },
                                            );
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .truncate()
                                .child(current_dir_label),
                        ),
                )
                .child(
                    action_pill(
                        "files-refresh",
                        "Refresh",
                        true,
                        tokens.text_secondary,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, window, cx| {
                        app.select_right_tab(RightPaneTab::Files, window, cx);
                    })),
                ),
        )
        .child(tree_el)
        .child(viewer_el)
}

fn render_checkpoints_tab(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let cp_state = &app.state.right_pane.checkpoints;
    let busy = app.state.action_in_flight;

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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .truncate()
                                    .child(summary),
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
                .py_1p5()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Checkpoints"),
                )
                .child(
                    action_pill("cp-refresh", "Refresh", true, tokens.text_secondary, tokens)
                        .on_click(cx.listener(|app, _ev, window, cx| {
                            app.select_right_tab(RightPaneTab::Checkpoints, window, cx);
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
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let focused = app.state.input_focus == InputFocus::Terminal;
    let screen_opt = app.state.active_terminal();
    let scroll_offset = screen_opt.map_or(0, |s| s.scroll_offset());
    let is_exited = screen_opt.is_some_and(|s| s.is_exited());
    let exit_code = screen_opt.and_then(|s| s.exited());
    let (rows, cols) = screen_opt.map_or((24, 80), |s| s.size());

    let mut grid_el = div()
        .id("terminal-viewport")
        .cursor_text()
        .flex_1()
        .min_h_0()
        .w_full()
        .p_2()
        .bg(ThemeTokens::color(tokens.bg_code))
        .font_family("Consolas")
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.state.input_focus = InputFocus::Terminal;
            cx.notify();
        }))
        .on_scroll_wheel(cx.listener(|app, ev: &gpui::ScrollWheelEvent, _w, cx| {
            let delta_lines = match ev.delta {
                ScrollDelta::Lines(pt) => pt.y.round() as i32,
                ScrollDelta::Pixels(pt) => (f32::from(pt.y) / 16.0).round() as i32,
            };
            if let Some(screen) = app.state.active_terminal_mut() {
                if delta_lines > 0 {
                    screen.scroll_up(delta_lines as usize);
                } else if delta_lines < 0 {
                    screen.scroll_down(delta_lines.unsigned_abs() as usize);
                }
                cx.notify();
            }
        }));

    if let Some(screen) = screen_opt {
        let grid = screen.cells();
        let cursor = screen.cursor_position();
        let show_cursor = !screen.cursor_hidden() && scroll_offset == 0;

        for (r_idx, row_cells) in grid.iter().enumerate() {
            let row_u16 = r_idx as u16;
            let cursor_col = (show_cursor && cursor.0 == row_u16).then_some(usize::from(cursor.1));
            grid_el = grid_el.child(render_terminal_row(row_cells, cursor_col, tokens));
        }
    } else {
        grid_el = grid_el.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Starting terminal…"),
        );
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
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(if focused {
                            tokens.accent
                        } else {
                            tokens.text_muted
                        }))
                        .child(if focused {
                            format!("Focused ({cols}x{rows}) · F6 to leave")
                        } else {
                            format!("Terminal ({cols}x{rows}) · click to focus")
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(scroll_offset > 0, |row| {
                            row.child(
                                action_pill("term-bottom", "Bottom", true, tokens.accent, tokens)
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        if let Some(screen) = app.state.active_terminal_mut() {
                                            screen.scroll_to_bottom();
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(
                            action_pill(
                                "term-restart",
                                "Restart",
                                true,
                                tokens.text_secondary,
                                tokens,
                            )
                            .on_click(cx.listener(
                                |app, _ev, window, cx| {
                                    app.restart_terminal(window, cx);
                                },
                            )),
                        ),
                ),
        )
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
                    .px_2()
                    .py_1()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .border_b_1()
                    .border_color(ThemeTokens::color(tokens.warning))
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
                            tokens.accent,
                            tokens,
                        )
                        .on_click(cx.listener(|app, _ev, window, cx| {
                            app.restart_terminal(window, cx);
                        })),
                    ),
            )
        })
        .child(grid_el)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RunStyle {
    fg: u32,
    bg: u32,
    bold: bool,
    italic: bool,
    underline: bool,
}

fn render_terminal_row(
    cells: &[TerminalCell],
    cursor_col: Option<usize>,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let mut row = div().flex().flex_row().h(px(16.0)).items_center();
    let mut current_style: Option<RunStyle> = None;
    let mut current_text = String::new();

    let flush = |row: gpui::Div, style: RunStyle, text: String| {
        let mut span = div()
            .text_xs()
            .text_color(ThemeTokens::color(style.fg))
            .bg(ThemeTokens::color(style.bg))
            .whitespace_nowrap()
            .child(text);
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
        let mut bg = term_color_packed(cell.bg, false, tokens);
        let is_cursor = cursor_col == Some(col_idx);
        if cell.inverse ^ is_cursor {
            std::mem::swap(&mut fg, &mut bg);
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
        .px_2()
        .py_0p5()
        .rounded_md()
        .bg(ThemeTokens::color(tokens.bg_pill))
        .text_xs()
        .text_color(ThemeTokens::color(if enabled {
            color
        } else {
            tokens.text_muted
        }))
        .child(label)
}
