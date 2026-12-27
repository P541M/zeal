use super::{
    group_label, grouped_card, icon_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, toggle_switch,
};
use crate::icons::Icon;
use crate::settings_model::step_value;
use crate::theme::ThemeTokens;
use crate::views::{MONO_FONT, ZealGuiApp};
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

    let idle_presets: [(&str, Option<u64>); 4] = [
        ("Off", None),
        ("5m", Some(300)),
        ("15m", Some(900)),
        ("30m", Some(1800)),
    ];
    let mut idle_row = segmented_group(tokens);
    for (idx, (label, secs)) in idle_presets.iter().copied().enumerate() {
        let active = cfg.daemon.idle_shutdown_secs == secs;
        idle_row = idle_row.child(
            segment_pill(("daemon-idle", idx), label, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| match secs {
                    Some(v) => {
                        app.set_config_value("daemon", "idle_shutdown_secs", &v.to_string(), cx)
                    }
                    None => app.remove_config_key("daemon", "idle_shutdown_secs", cx),
                },
            )),
        );
    }

    let cp_enabled = cfg.checkpoints.enabled;
    let cp_mb = cfg.checkpoints.max_file_mb;

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "General",
            "Daemon lifecycle, logging, and shadow checkpoint defaults.",
            tokens,
        ))
        .child(group_label("Daemon & logging", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    "Log level",
                    Some("Applies after restarting Zeal."),
                    level_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Daemon idle shutdown",
                    Some("Automatically stop the background daemon when idle."),
                    idle_row,
                    tokens,
                )),
        )
        .child(group_label("Checkpoints", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    "Shadow Git checkpoints",
                    Some("Snapshot workspace changes before each agent turn."),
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
                    "Max checkpointed file size",
                    Some("Larger files are skipped when creating shadow snapshots."),
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(tokens.bg_canvas))
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(format!("{cp_mb} MiB")),
                        )
                        .child(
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
                        )
                        .child(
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
                        ),
                    tokens,
                )),
        )
}
