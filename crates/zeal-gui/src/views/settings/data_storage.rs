//! Data & Storage settings section: real local storage footprint breakdown and
//! safe cleanup for orphaned worktrees.

use super::{
    danger_pill, empty_card_row, group_label, grouped_card, option_pill, row_divider,
    section_heading, setting_row,
};
use crate::actions::{PendingConfirmation, sanitize_single_line};
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::format_bytes;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px, relative,
};

fn legend_item(label: &str, bytes: u64, color: u32, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(font_size::TRIGGER))
        .child(
            div()
                .size(px(8.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(ThemeTokens::color(color)),
        )
        .child(
            div()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(label.to_string()),
        )
        .child(
            div()
                .font_family(MONO_FONT)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(format_bytes(bytes)),
        )
}

pub(super) fn render_data_storage_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let ws = app.state.workspace_root.clone();
    let ws_refresh = ws.clone();
    let has_workspace = !ws.is_empty();

    let refresh_btn = option_pill(("storage-refresh", 0), "Refresh", false, tokens)
        .when(!has_workspace, |btn| btn.cursor_default().opacity(0.45))
        .when(has_workspace, |btn| {
            btn.on_click(cx.listener(move |app, _ev, _w, cx| {
                let cmd = app.state.settings.build_disk_usage_command(&ws_refresh);
                app.send(cmd);
                cx.notify();
            }))
        });

    let header = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().flex_1().min_w_0().child(section_heading(
            "Data & Storage",
            "Local disk usage and safe cleanup for orphaned worktrees.",
            tokens,
        )))
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .child(refresh_btn),
        );

    let usage_card = match &settings.disk_usage {
        Some(report) => {
            let total_bytes = report.db_bytes.saturating_add(report.shadow_bytes);
            let db_frac = if total_bytes > 0 {
                (report.db_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let shadow_frac = if total_bytes > 0 {
                (report.shadow_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };

            grouped_card(tokens)
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .flex_col()
                        .gap_2p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child("Database & checkpoints"),
                                )
                                .child(
                                    div()
                                        .font_family(MONO_FONT)
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(format_bytes(total_bytes)),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .overflow_hidden()
                                .flex()
                                .when(db_frac > 0.0, |bar| {
                                    bar.child(
                                        div()
                                            .h_full()
                                            .w(relative(db_frac))
                                            .bg(ThemeTokens::color(tokens.accent)),
                                    )
                                })
                                .when(shadow_frac > 0.0, |bar| {
                                    bar.child(
                                        div()
                                            .h_full()
                                            .w(relative(shadow_frac))
                                            .bg(ThemeTokens::color(tokens.text_secondary)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_x_4()
                                .gap_y_1()
                                .child(legend_item(
                                    "SQLite database",
                                    report.db_bytes,
                                    tokens.accent,
                                    tokens,
                                ))
                                .child(legend_item(
                                    "Shadow Git checkpoints",
                                    report.shadow_bytes,
                                    tokens.text_secondary,
                                    tokens,
                                )),
                        ),
                )
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "SQLite database",
                    Some("Sessions, events, memories, and audit history."),
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format_bytes(report.db_bytes)),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Shadow Git checkpoints",
                    Some("Local workspace snapshots for instant rewind."),
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format_bytes(report.shadow_bytes)),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Managed worktrees",
                    Some("Active and retained isolated Git worktrees."),
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(report.worktree_count.to_string()),
                    tokens,
                ))
        }
        None if !has_workspace => grouped_card(tokens).child(empty_card_row(
            Icon::HardDrive,
            "No workspace open",
            Some("Open a workspace to inspect its local storage footprint."),
            tokens,
        )),
        None => grouped_card(tokens).child(
            div()
                .px_4()
                .py_3()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(lucide_icon(Icon::HardDrive, 14.0, tokens.text_muted))
                .child("Loading storage usage…"),
        ),
    };

    let ws_for_cleanup = ws;
    let can_cleanup = has_workspace && !settings.cleaning_worktrees;
    let cleanup_label = if settings.cleaning_worktrees {
        "Cleaning…"
    } else {
        "Clean Up"
    };
    let cleanup_btn = danger_pill(("cleanup-worktrees-btn", 0), cleanup_label, tokens)
        .when(!can_cleanup, |btn| btn.cursor_default().opacity(0.45))
        .when(can_cleanup, |btn| {
            btn.on_click(cx.listener(move |app, _ev, _w, cx| {
                if !ws_for_cleanup.is_empty() {
                    app.state
                        .request_confirmation(PendingConfirmation::CleanupOrphanWorktrees {
                            workspace_root: ws_for_cleanup.clone(),
                        });
                    cx.notify();
                }
            }))
        });

    let cleanup_card = grouped_card(tokens)
        .child(setting_row(
            app,
            "Orphan worktree cleanup",
            Some("Removes clean, unused Zeal worktrees; dirty or active worktrees are preserved."),
            cleanup_btn,
            tokens,
        ))
        .when_some(settings.last_cleanup.as_ref(), |card, (removed, kept)| {
            let mut result = div().px_4().py_3().flex().flex_col().gap_1p5().child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(format!(
                        "Last cleanup: {removed} removed, {} kept",
                        kept.len()
                    )),
            );
            for wt in kept {
                result = result.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(tokens.surface_canvas))
                        .text_xs()
                        .font_family(MONO_FONT)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!(
                            "{}: {}",
                            sanitize_single_line(&wt.worktree_id),
                            app.state.shown(&sanitize_single_line(&wt.reason))
                        )),
                );
            }
            card.child(row_divider(tokens)).child(result)
        });

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(header)
        .child(group_label("Local storage footprint", tokens))
        .child(usage_card)
        .child(group_label("Maintenance", tokens))
        .child(cleanup_card)
}
