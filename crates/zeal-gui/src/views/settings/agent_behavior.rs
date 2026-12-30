//! Agent behavior settings: native defaults, concurrency, review gates, and routing.

use super::{
    group_label, grouped_card, icon_pill, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, stepper_pill, toggle_switch,
};
use crate::actions::sanitize_single_line;
use crate::icons::Icon;
use crate::settings_model::{SettingsFocus, step_value};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar};
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px};

pub(super) fn render_agent_behavior_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let cfg = &settings.parsed_config;

    let llm = &cfg.llm;
    let caching = llm.prompt_caching;
    let max_tokens = llm.max_tokens;
    let max_steps = llm.max_steps;
    let model_focused = settings.focus == SettingsFocus::DefaultModel;

    let mut tokens_row = segmented_group(tokens);
    for (idx, val) in [4096u32, 8192, 16384, 32768].iter().copied().enumerate() {
        tokens_row = tokens_row.child(
            segment_pill(
                ("llm-max-tok", idx),
                &val.to_string(),
                max_tokens == val,
                tokens,
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.set_config_value("llm", "max_tokens", &val.to_string(), cx);
            })),
        );
    }

    let max_conc = cfg.queue.max_concurrent;
    let max_per = cfg.queue.max_per_backend;
    let pre_merge = cfg.review.require_pre_merge_review;

    let fallback_list: Vec<&str> = cfg
        .routing
        .fallback_order
        .iter()
        .map(|b| b.as_str())
        .collect();
    let fallback_text = if fallback_list.is_empty() {
        "None configured".to_string()
    } else {
        sanitize_single_line(&fallback_list.join(" → "))
    };
    let acp_default = if cfg.acp.default_agent.trim().is_empty() {
        "Not set".to_string()
    } else {
        sanitize_single_line(&cfg.acp.default_agent)
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Agent behavior",
            "Routing, defaults, and concurrency for native and external agents.",
            tokens,
        ))
        .child(group_label("Native agent defaults", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Default model",
                    Some("Used for new sessions on the native backend."),
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("default-model-input")
                                .cursor_text()
                                .w(px(220.0))
                                .h(px(32.0))
                                .px_3()
                                .rounded(px(radius::CONTROL))
                                .border_1()
                                .border_color(ThemeTokens::color(if model_focused {
                                    tokens.border_focus
                                } else {
                                    tokens.border_hairline
                                }))
                                .bg(ThemeTokens::color(tokens.surface_input_subtle))
                                .flex()
                                .items_center()
                                .text_size(px(font_size::TRIGGER))
                                .font_family(MONO_FONT)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(sanitize_single_line(&settings.default_model_input)),
                                )
                                .when(model_focused, |row| {
                                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                })
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.focus = SettingsFocus::DefaultModel;
                                    cx.notify();
                                })),
                        )
                        .child(
                            option_pill(("save-default-model", 0), "Save", false, tokens)
                                .h(px(32.0))
                                .px_3()
                                .flex()
                                .items_center()
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.apply_default_model_input(cx);
                                })),
                        ),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Prompt caching",
                    Some("Cache repeated system and context prefixes when supported."),
                    toggle_switch(("llm-cache", 0), caching, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if caching { "false" } else { "true" };
                            app.set_config_value("llm", "prompt_caching", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Max output tokens",
                    Some("Upper limit on tokens generated per assistant turn."),
                    tokens_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Max tool loop steps",
                    Some("Maximum sequential tool calls per turn."),
                    stepper_pill(
                        max_steps.to_string(),
                        icon_pill(("llm-steps", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_steps, -5, 5..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value("llm", "max_steps", &next.to_string(), cx);
                            },
                        )),
                        icon_pill(("llm-steps", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_steps, 5, 0..=100) else {
                                    return;
                                };
                                app.set_config_value("llm", "max_steps", &next.to_string(), cx);
                            },
                        )),
                        tokens,
                    ),
                    tokens,
                )),
        )
        .child(group_label("Concurrency & review", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Max concurrent tasks",
                    Some("Total parallel agent tasks running across all backends."),
                    stepper_pill(
                        max_conc.to_string(),
                        icon_pill(("q-conc", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_conc, -1, 1..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_concurrent",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("q-conc", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_conc, 1, 0..=8) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_concurrent",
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
                    "Max per backend",
                    Some("Concurrency cap for any single model provider or CLI."),
                    stepper_pill(
                        max_per.to_string(),
                        icon_pill(("q-per", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_per, -1, 1..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_per_backend",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("q-per", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_per, 1, 0..=4) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_per_backend",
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
                    "Require pre-merge cross-review",
                    Some("Gate worktree merges behind an automated cross-backend review."),
                    toggle_switch(("pre-merge-rev", 0), pre_merge, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if pre_merge { "false" } else { "true" };
                            app.set_config_value("review", "require_pre_merge_review", next, cx);
                        },
                    )),
                    tokens,
                )),
        )
        .child(group_label("Routing & advanced", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Fallback order",
                    Some(&fallback_text),
                    option_pill(
                        ("edit-routing-config", 0),
                        "Edit in config.toml",
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.open_settings_raw();
                        cx.notify();
                    })),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "ACP default agent",
                    Some("Used when starting an ACP session without choosing an agent."),
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(acp_default),
                    tokens,
                )),
        )
}
