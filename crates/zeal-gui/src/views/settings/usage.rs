//! Usage & Export settings section: local token and estimated spend breakdown
//! with clipboard CSV/JSON export.

use super::{
    empty_card_row, group_label, grouped_card, option_pill, row_divider, section_heading,
    segment_pill, segmented_group,
};
use crate::actions::sanitize_single_line;
use crate::icons::Icon;
use crate::settings_model::{
    PROFILE_RANGES, export_usage_csv, export_usage_json, format_compact_number, format_cost_micros,
    usage_query_days,
};
use crate::theme::{ThemeTokens, font_size};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{
    ClipboardItem, Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px,
    relative,
};
use zeal_protocol::{ClientCommand, UsageRow};

fn row_total_tokens(row: &UsageRow) -> u64 {
    row.input_tokens
        .unwrap_or(0)
        .saturating_add(row.output_tokens.unwrap_or(0))
}

fn summary_metric(label: &str, value: String, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(120.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(label.to_string()),
        )
        .child(
            div()
                .font_family(MONO_FONT)
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(value),
        )
}

pub(super) fn render_usage_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let active_days = settings.usage_days;

    let mut range_bar = segmented_group(tokens);
    for (idx, &(days, label)) in PROFILE_RANGES.iter().enumerate() {
        range_bar = range_bar.child(
            segment_pill(("usage-range", idx), label, active_days == days, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    app.state.settings.usage_days = days;
                    app.send(ClientCommand::GetUsage {
                        session_id: None,
                        days: usage_query_days(days),
                    });
                    cx.notify();
                }),
            ),
        );
    }

    let controls_card = grouped_card(tokens).child(
        div()
            .px_3()
            .py_2p5()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(range_bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        option_pill(("export-csv", 0), "Copy CSV", false, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                let csv = export_usage_csv(&app.state.settings.usage_rows);
                                cx.write_to_clipboard(ClipboardItem::new_string(csv));
                                app.state.settings.feedback_message = Some(format!(
                                    "Copied {} usage row(s) as CSV to clipboard.",
                                    app.state.settings.usage_rows.len()
                                ));
                                app.state.settings.feedback_is_error = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        option_pill(("export-json", 0), "Copy JSON", false, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                let json = export_usage_json(&app.state.settings.usage_rows);
                                cx.write_to_clipboard(ClipboardItem::new_string(json));
                                app.state.settings.feedback_message = Some(format!(
                                    "Copied {} usage row(s) as JSON to clipboard.",
                                    app.state.settings.usage_rows.len()
                                ));
                                app.state.settings.feedback_is_error = false;
                                cx.notify();
                            }),
                        ),
                    ),
            ),
    );

    let breakdown_card = if settings.usage_rows.is_empty() {
        grouped_card(tokens).child(empty_card_row(
            Icon::ChartColumn,
            "No usage entries in this window",
            Some("Recorded turns for the selected range will appear here."),
            tokens,
        ))
    } else {
        let mut total_tokens: u64 = 0;
        let mut total_turns: u64 = 0;
        let mut total_cost: u64 = 0;
        let mut has_any_cost = false;
        let mut has_gaps = false;
        let mut max_tokens: u64 = 0;

        for row in &settings.usage_rows {
            let tok = row_total_tokens(row);
            total_tokens = total_tokens.saturating_add(tok);
            total_turns = total_turns.saturating_add(row.turns);
            if let Some(cost) = row.cost_micros {
                has_any_cost = true;
                total_cost = total_cost.saturating_add(cost);
            } else {
                has_gaps = true;
            }
            if row.has_gaps {
                has_gaps = true;
            }
            max_tokens = max_tokens.max(tok);
        }

        let cost_label = if has_any_cost {
            format!(
                "{}{}",
                format_cost_micros(Some(total_cost)),
                if has_gaps { " (partial)" } else { "" }
            )
        } else {
            "-".to_string()
        };

        let mut card = grouped_card(tokens).child(
            div()
                .px_4()
                .py_3()
                .flex()
                .flex_wrap()
                .items_start()
                .gap_4()
                .child(summary_metric(
                    if has_gaps {
                        "Reported tokens (partial)"
                    } else {
                        "Reported tokens"
                    },
                    format!("{} tok", format_compact_number(total_tokens)),
                    tokens,
                ))
                .child(summary_metric("Turns", total_turns.to_string(), tokens))
                .child(summary_metric("Estimated spend", cost_label, tokens)),
        );

        for row in &settings.usage_rows {
            let model = row
                .model
                .as_deref()
                .map(sanitize_single_line)
                .unwrap_or_else(|| "default".to_string());
            let total_tok = row_total_tokens(row);
            let frac = if max_tokens > 0 {
                (total_tok as f32 / max_tokens as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };

            card = card.child(row_divider(tokens)).child(
                div()
                    .px_4()
                    .py_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .min_w_0()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .truncate()
                                    .child(format!("{} · {model}", row.backend.as_str())),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .font_family(MONO_FONT)
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(format!(
                                        "{} tok · {} turns · {}{}",
                                        format_compact_number(total_tok),
                                        row.turns,
                                        format_cost_micros(row.cost_micros),
                                        if row.has_gaps { " (partial)" } else { "" }
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.0))
                            .rounded_full()
                            .bg(ThemeTokens::color(tokens.surface_subtle))
                            .overflow_hidden()
                            .when(frac > 0.0, |track| {
                                track.child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(ThemeTokens::color(tokens.accent)),
                                )
                            }),
                    ),
            );
        }

        card
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Usage & Export",
            "Local token and estimated spend totals. Export copies to your clipboard.",
            tokens,
        ))
        .child(controls_card)
        .child(
            super::search_row(app, "Token & spend breakdown", tokens)
                .child(group_label("Token & spend breakdown", tokens)),
        )
        .child(breakdown_card)
}
