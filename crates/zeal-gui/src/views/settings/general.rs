use super::{
    group_label, grouped_card, icon_pill, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, stepper_pill, toggle_switch,
};
use crate::icons::Icon;
use crate::settings_model::{SettingsSection, step_value};
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*};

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

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading("General", "", tokens))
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
