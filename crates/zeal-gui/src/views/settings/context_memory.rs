//! Context & Memory settings: compaction, repo map, LSP, and saved memories by scope.

use super::{
    danger_pill, empty_card_row, group_label, grouped_card, icon_pill, inline_search_bar,
    option_pill, row_divider, section_heading, setting_row, status_badge, stepper_pill,
    toggle_switch,
};
use crate::actions::{PendingConfirmation, sanitize_untrusted_text};
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::{SettingsFocus, step_value};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, text_tooltip};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{ClientCommand, MemoryEntry, MemoryProvenance, MemoryScope};

fn render_memory_row(
    idx: usize,
    mem: &MemoryEntry,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let (prov_label, prov_fg, prov_bg) = match mem.provenance {
        MemoryProvenance::User => ("User", tokens.text_primary, tokens.surface_subtle),
        MemoryProvenance::VerifiedTurn => {
            ("Verified", tokens.status_ready_text, tokens.status_ready_bg)
        }
        MemoryProvenance::ExternalTainted => ("External", tokens.warning, tokens.status_warning_bg),
    };
    let (approval_label, approval_fg, approval_bg) = if mem.approved {
        ("Approved", tokens.status_ready_text, tokens.status_ready_bg)
    } else {
        ("Pending approval", tokens.warning, tokens.status_warning_bg)
    };
    let mem_id_approve = mem.id.clone();
    let mem_id_delete = mem.id.clone();

    div()
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(radius::ROW))
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(status_badge(prov_label, prov_fg, prov_bg))
                        .child(status_badge(approval_label, approval_fg, approval_bg)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .when(!mem.approved, |row| {
                            row.child(
                                option_pill(("mem-approve", idx), "Approve", true, tokens)
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        if let Some(sid) = app.state.active_session_id.clone() {
                                            app.send(ClientCommand::ApproveMemory {
                                                session_id: sid,
                                                memory_id: mem_id_approve.clone(),
                                            });
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(danger_pill(("mem-del", idx), "Delete", tokens).on_click(
                            cx.listener(move |app, _ev, _w, cx| {
                                if let Some(sid) = app.state.active_session_id.clone() {
                                    app.state.request_confirmation(
                                        PendingConfirmation::DeleteMemory {
                                            session_id: sid,
                                            memory_id: mem_id_delete.clone(),
                                        },
                                    );
                                    cx.notify();
                                }
                            }),
                        )),
                ),
        )
        .child(
            div()
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(sanitize_untrusted_text(&mem.content)),
        )
        .when(!mem.approved, |col| {
            col.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(if mem.provenance == MemoryProvenance::ExternalTainted {
                        "From external content. Review before approving for future turns."
                    } else {
                        "Held until you approve it for future turns."
                    }),
            )
        })
}

fn scope_header(label: &str, count: usize, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .px(px(12.0))
        .pt(px(10.0))
        .pb(px(4.0))
        .flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .text_size(px(font_size::SECTION_HEADER))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(format!("{label} · {count}")),
        )
}

pub(super) fn render_context_memory_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let cfg = &settings.parsed_config;
    let auto_compact = cfg.context.auto_compact;
    let compact_pct = cfg.context.compact_at_percent;
    let mem_enabled = cfg.memory.enabled;
    let lsp_enabled = cfg.lsp.enabled;
    let repo_map = cfg.repo_map.enabled;

    let mut mem_card = grouped_card(tokens).child(
        div()
            .w_full()
            .px(px(10.0))
            .py(px(8.0))
            .flex()
            .items_center()
            .gap_2()
            .child(inline_search_bar(
                app,
                "memory-filter-input",
                &settings.memory_filter,
                "Filter memories (press Enter to search)…",
                SettingsFocus::MemoryFilter,
                tokens,
                cx,
            ))
            .child(
                div()
                    .id("mem-refresh")
                    .tab_index(0)
                    .focus(super::super::provider_login::focus_style(tokens))
                    .tooltip(text_tooltip("Refresh memories".to_string(), tokens))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .w(px(32.0))
                    .h(px(32.0))
                    .rounded(px(radius::CONTROL))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(lucide_icon(Icon::RotateCcw, 14.0, tokens.text_secondary))
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if let Some(sid) = app.state.active_session_id.clone() {
                            let cmd = app.state.settings.build_list_memories_command(&sid);
                            app.send(cmd);
                            cx.notify();
                        }
                    })),
            ),
    );

    if settings.memories.is_empty() {
        mem_card = mem_card.child(row_divider(tokens)).child(empty_card_row(
            Icon::Brain,
            "No saved memories",
            Some("Memories saved by you or approved from sessions appear here."),
            tokens,
        ));
    } else {
        let workspace_memories: Vec<(usize, &MemoryEntry)> = settings
            .memories
            .iter()
            .enumerate()
            .filter(|(_, m)| m.scope == MemoryScope::Workspace)
            .collect();
        let global_memories: Vec<(usize, &MemoryEntry)> = settings
            .memories
            .iter()
            .enumerate()
            .filter(|(_, m)| m.scope == MemoryScope::Global)
            .collect();

        if !workspace_memories.is_empty() {
            mem_card = mem_card.child(row_divider(tokens)).child(scope_header(
                "Workspace",
                workspace_memories.len(),
                tokens,
            ));
            for (pos, (idx, mem)) in workspace_memories.into_iter().enumerate() {
                if pos > 0 {
                    mem_card = mem_card.child(row_divider(tokens));
                }
                mem_card = mem_card.child(render_memory_row(idx, mem, tokens, cx));
            }
        }

        if !global_memories.is_empty() {
            mem_card = mem_card.child(row_divider(tokens)).child(scope_header(
                "Global",
                global_memories.len(),
                tokens,
            ));
            for (pos, (idx, mem)) in global_memories.into_iter().enumerate() {
                if pos > 0 {
                    mem_card = mem_card.child(row_divider(tokens));
                }
                mem_card = mem_card.child(render_memory_row(idx, mem, tokens, cx));
            }
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Context & Memory",
            "Automatic compaction, context indexing, and saved memories by scope.",
            tokens,
        ))
        .child(group_label("Context & compaction", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Auto-compaction",
                    Some("Automatically summarize older turns before hitting the context limit."),
                    toggle_switch(("ctx-compact", 0), auto_compact, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if auto_compact { "false" } else { "true" };
                            app.set_config_value("context", "auto_compact", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Compaction threshold",
                    Some("Trigger auto-compaction when context utilization reaches this level."),
                    stepper_pill(
                        format!("{compact_pct}%"),
                        icon_pill(("ctx-pct", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(compact_pct, -5, 20..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "context",
                                    "compact_at_percent",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("ctx-pct", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(compact_pct, 5, 0..=90) else {
                                    return;
                                };
                                app.set_config_value(
                                    "context",
                                    "compact_at_percent",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        tokens,
                    ),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Persistent memory",
                    Some("Remember project conventions and user preferences across sessions."),
                    toggle_switch(("mem-enabled", 0), mem_enabled, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if mem_enabled { "false" } else { "true" };
                            app.set_config_value("memory", "enabled", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Tree-sitter repo map",
                    Some("Index workspace symbols for fast structural code navigation."),
                    toggle_switch(("repo-map", 0), repo_map, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if repo_map { "false" } else { "true" };
                            app.set_config_value("repo_map", "enabled", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "LSP diagnostics",
                    Some("Surface language server errors and warnings to the agent."),
                    toggle_switch(("lsp-en", 0), lsp_enabled, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if lsp_enabled { "false" } else { "true" };
                            app.set_config_value("lsp", "enabled", next, cx);
                        },
                    )),
                    tokens,
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(group_label("Saved memories", tokens))
                .child(
                    div()
                        .px(px(16.0))
                        .pb_1()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Deleting a memory removes it permanently from future turns."),
                ),
        )
        .child(mem_card)
}
