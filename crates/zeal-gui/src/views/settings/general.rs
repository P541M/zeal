use super::{
    group_label, grouped_card, icon_pill, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, stepper_pill, toggle_switch,
};
use crate::icons::Icon;
use crate::settings_model::{SettingsSection, step_value};
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*};
use zeal_core::{SendShortcut, SidebarGrouping};

pub(super) fn render_general_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let cfg = &app.state.settings.parsed_config;
    let levels = ["error", "warn", "info", "debug", "trace"];
    let mut level_row = segmented_group(tokens);
    for (idx, level) in levels.iter().enumerate() {
        let active = cfg.logging.level.eq_ignore_ascii_case(level);
        let lit = format!("\"{level}\"");
        level_row = level_row.child(
            segment_pill(("log-level", idx), level, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("logging", "level", &lit, cx);
                },
            )),
        );
    }

    let idle_presets = [("Off", 0), ("5m", 300), ("15m", 900), ("30m", 1800)];
    let mut idle_row = segmented_group(tokens);
    for (idx, (label, secs)) in idle_presets.into_iter().enumerate() {
        let active = cfg.daemon.idle_shutdown_secs.unwrap_or_default() == secs;
        idle_row = idle_row.child(
            segment_pill(("daemon-idle", idx), label, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("daemon", "idle_shutdown_secs", &secs.to_string(), cx)
                },
            )),
        );
    }

    let cp_enabled = cfg.checkpoints.enabled;
    let cp_mb = cfg.checkpoints.max_file_mb;
    let desktop = &cfg.desktop;
    let send_shortcut = desktop.send_shortcut;
    let compact_tools = desktop.compact_tool_summaries;
    let close_pane_on_last = desktop.close_right_pane_on_last_tab;
    let sidebar_grouping = desktop.sidebar_grouping;
    let hide_completed = desktop.hide_completed_chats;

    let alt_send_label = if cfg!(target_os = "macos") {
        "Cmd+Enter"
    } else {
        "Ctrl+Enter"
    };
    let mut send_row = segmented_group(tokens);
    for (idx, (label, choice)) in [
        ("Enter", SendShortcut::Enter),
        (alt_send_label, SendShortcut::CtrlEnter),
    ]
    .into_iter()
    .enumerate()
    {
        let active = send_shortcut == choice;
        let lit = format!("\"{}\"", choice.as_str());
        send_row = send_row.child(
            segment_pill(("send-shortcut", idx), label, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("desktop", "send_shortcut", &lit, cx);
                },
            )),
        );
    }

    let mut grouping_row = segmented_group(tokens);
    for (idx, (label, choice)) in [
        ("Projects", SidebarGrouping::ByProject),
        ("Recent", SidebarGrouping::RecentActivity),
    ]
    .into_iter()
    .enumerate()
    {
        let active = sidebar_grouping == choice;
        let lit = format!("\"{}\"", choice.as_str());
        grouping_row = grouping_row.child(
            segment_pill(("sidebar-grouping", idx), label, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("desktop", "sidebar_grouping", &lit, cx);
                },
            )),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading("General", "", tokens))
        .child(group_label("Chat & workspace", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Send messages with",
                    Some("Applies to main and side chat. Shift+Enter always starts a new line."),
                    send_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Compact tool summaries",
                    Some("Show collapsed tool activity as a single compact line. Errors stay visible."),
                    toggle_switch(("compact-tools", 0), compact_tools, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            let next = if compact_tools { "false" } else { "true" };
                            app.set_config_value("desktop", "compact_tool_summaries", next, cx);
                        }),
                    ),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Close right pane with its last tab",
                    Some("Otherwise the pane stays open on its launcher."),
                    toggle_switch(("close-pane-last-tab", 0), close_pane_on_last, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            let next = if close_pane_on_last { "false" } else { "true" };
                            app.set_config_value(
                                "desktop",
                                "close_right_pane_on_last_tab",
                                next,
                                cx,
                            );
                        }),
                    ),
                    tokens,
                )),
        )
        .child(group_label("Sidebar & activity", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Sidebar grouping",
                    Some("Group chats by project folder or show one chronological list."),
                    grouping_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Hide completed chats",
                    Some("Keep pinned, active, running, failed, and approval-waiting chats visible."),
                    toggle_switch(("hide-completed-chats", 0), hide_completed, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            let next = if hide_completed { "false" } else { "true" };
                            app.set_config_value("desktop", "hide_completed_chats", next, cx);
                        }),
                    ),
                    tokens,
                )),
        )
        .child(group_label("Checkpoints", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Shadow Git checkpoints",
                    Some("Keep a local snapshot before each agent turn."),
                    toggle_switch(("cp-enabled", 0), cp_enabled, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if cp_enabled { "false" } else { "true" };
                            app.set_config_value("checkpoints", "enabled", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Max checkpointed file size",
                    Some(if cp_enabled {
                        "Skip larger files when taking snapshots."
                    } else {
                        "Applies when checkpoints are enabled."
                    }),
                    stepper_pill(
                        format!("{cp_mb} MiB"),
                        icon_pill(("cp-mb", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(cp_mb, -1, 1..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "checkpoints",
                                    "max_file_mb",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("cp-mb", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(cp_mb, 1, 0..=100) else {
                                    return;
                                };
                                app.set_config_value(
                                    "checkpoints",
                                    "max_file_mb",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        tokens,
                    ),
                    tokens,
                )),
        )
        .child(group_label("Updates", tokens))
        .child(grouped_card(tokens).child(setting_row(
            app,
            "About & Updates",
            Some(concat!(
                "Zeal ",
                env!("CARGO_PKG_VERSION"),
                " · Check for updates and manage the update channel."
            )),
            option_pill(("general-open-about", 0), "Open", false, tokens).on_click(cx.listener(
                |app, _ev, _w, cx| {
                    app.select_settings_section(SettingsSection::About, cx);
                },
            )),
            tokens,
        )))
        .child(group_label("Daemon & logging", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Log level",
                    Some("Applies after restarting Zeal."),
                    level_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Daemon idle shutdown",
                    Some("Stop the daemon after this much idle time. Applies after restart."),
                    idle_row,
                    tokens,
                )),
        )
        .child(group_label("Setup", tokens))
        .child(grouped_card(tokens).child(setting_row(
            app,
            "Run setup",
            Some("Choose an agent and project again. Your chat and draft stay open."),
            option_pill(("run-setup", 0), "Run setup", false, tokens).on_click(cx.listener(
                |app, _ev, _w, cx| {
                    app.state.open_setup_from_settings();
                    cx.notify();
                },
            )),
            tokens,
        )))
}
