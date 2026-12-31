//! Local activity heatmap, range totals, tool counts and usage by backend or model.

use super::settings::{
    grouped_card, icon_pill, option_pill, row_divider, section_heading, segment_pill,
    segmented_group,
};
use super::text_tooltip;
use crate::actions::sanitize_single_line;
use crate::icons::Icon;
use crate::settings_model::{
    PROFILE_RANGES, WEEKDAY_LABELS, format_compact_number, format_cost_micros, tooltip_for_bucket,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px, relative,
};
use zeal_protocol::{ClientCommand, NamedCount, UsageRow};

pub(crate) fn render_profile_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let compact = app.state.appearance.density.is_compact();
    let active_days = settings.profile_days;

    let mut range_bar = segmented_group(tokens);
    for (idx, &(days, label)) in PROFILE_RANGES.iter().enumerate() {
        range_bar = range_bar.child(
            segment_pill(("profile-range", idx), label, active_days == days, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    app.state.settings.profile_days = days;
                    app.send(ClientCommand::GetProfileStats { days });
                    cx.notify();
                }),
            ),
        );
    }

    let header = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(section_heading(
            "Profile & Activity",
            "Usage on this device.",
            tokens,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(range_bar)
                .child(
                    icon_pill(("profile-refresh", 0), Icon::RotateCcw, tokens)
                        .h(px(28.0))
                        .rounded(px(radius::CONTROL))
                        .tooltip(text_tooltip("Refresh activity", tokens))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            let days = app.state.settings.profile_days;
                            app.send(ClientCommand::GetProfileStats { days });
                            cx.notify();
                        })),
                ),
        );

    let Some(stats) = &settings.profile_stats else {
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .child(header)
            .child(
                grouped_card(tokens)
                    .p_4()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .when(
                        !settings.feedback_is_error && app.state.disconnected.is_none(),
                        |el| {
                            el.child(super::Loading::new(
                                "Loading profile statistics…",
                                32.,
                                tokens,
                                app.state.appearance.reduced_motion,
                            ))
                        },
                    )
                    .when(
                        settings.feedback_is_error || app.state.disconnected.is_some(),
                        |el| el.child("Could not load activity. Check the connection and refresh."),
                    ),
            );
    };

    let streak_label = if stats.streak_days == 1 {
        "1 day".to_string()
    } else {
        format!("{} days", stats.streak_days)
    };

    let totals = div()
        .flex()
        .flex_wrap()
        .gap_3()
        .p_4()
        .child(metric(
            "Reported tokens",
            format_compact_number(stats.total_tokens),
            tokens,
        ))
        .child(metric("Turns", stats.total_turns.to_string(), tokens))
        .child(metric(
            "Estimated cost",
            format_cost_micros(stats.total_cost_micros),
            tokens,
        ))
        .child(metric("Current streak", streak_label, tokens));

    let grid = settings.heatmap_grid();
    let selected_day = settings.selected_day.as_deref();
    let cell_px = if compact { 12.0 } else { 14.0 };
    let cell_gap = if compact { 3.0 } else { 4.0 };

    // Show clean Mon / Wed / Fri weekday labels aligned to the grid rows.
    let mut weekday_col = div()
        .flex()
        .flex_col()
        .gap(px(cell_gap))
        .pr_2()
        .flex_shrink_0();
    for (row_idx, label) in WEEKDAY_LABELS.iter().enumerate() {
        let shown = matches!(row_idx, 0 | 2 | 4);
        weekday_col = weekday_col.child(
            div()
                .h(px(cell_px))
                .flex()
                .items_center()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(if shown { *label } else { "" }),
        );
    }

    let mut weeks_row = div()
        .id("profile-heatmap-scroll")
        .flex_1()
        .min_w_0()
        .overflow_x_scroll()
        .flex()
        .flex_row()
        .justify_between()
        .gap(px(cell_gap));

    for (week_idx, week) in grid.weeks.iter().enumerate() {
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(cell_gap))
            .w(px(cell_px))
            .min_w(px(8.0));
        for (day_idx, maybe_bucket) in week.iter().enumerate() {
            let cell_id = week_idx * 7 + day_idx;
            match maybe_bucket {
                None => {
                    col = col.child(
                        div()
                            .w_full()
                            .h(px(cell_px))
                            .rounded(px(3.0))
                            .bg(ThemeTokens::color(tokens.bg_canvas)),
                    );
                }
                Some(bucket) => {
                    let is_selected = selected_day == Some(bucket.day.as_str());
                    let day_key = bucket.day.clone();
                    let tip_text = tooltip_for_bucket(bucket);
                    let fill = tokens.heatmap_color(bucket.intensity);
                    col = col.child(
                        div()
                            .id(("hm-cell", cell_id))
                            .cursor_pointer()
                            .w_full()
                            .h(px(cell_px))
                            .rounded(px(3.0))
                            .bg(ThemeTokens::color(fill))
                            .when(is_selected, |el| {
                                el.border_1()
                                    .border_color(ThemeTokens::color(tokens.text_primary))
                            })
                            .hover(|s| {
                                s.border_1()
                                    .border_color(ThemeTokens::color(tokens.text_primary))
                            })
                            .tooltip(text_tooltip(tip_text, tokens))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.state.settings.select_heatmap_day(day_key.clone());
                                cx.notify();
                            })),
                    );
                }
            }
        }
        weeks_row = weeks_row.child(col);
    }

    let mut legend = div()
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child("Less");
    for level in 0..=4u8 {
        legend = legend.child(
            div()
                .w(px(11.0))
                .h(px(11.0))
                .rounded(px(3.0))
                .bg(ThemeTokens::color(tokens.heatmap_color(level))),
        );
    }
    legend = legend.child("More");

    let range_span = match (stats.daily_heatmap.first(), stats.daily_heatmap.last()) {
        (Some(first), Some(last)) => format!(
            "{} — {}",
            sanitize_single_line(&first.day),
            sanitize_single_line(&last.day)
        ),
        _ => "No activity recorded yet".to_string(),
    };

    let heatmap = div()
        .w_full()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Daily activity"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(range_span),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_start()
                .child(weekday_col)
                .child(weeks_row),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(if stats.total_turns == 0 {
                            "No turns recorded in this period."
                        } else {
                            "Select a day for details."
                        }),
                )
                .child(legend),
        );

    let selected_day_card = settings.selected_day_bucket().map(|bucket| {
        let top_backend = bucket
            .top_backend
            .as_deref()
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "none".to_string());
        div()
            .w_full()
            .px_4()
            .py_3()
            .bg(ThemeTokens::color(tokens.accent_soft))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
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
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(format!(
                                "Selected day · {}",
                                sanitize_single_line(&bucket.day)
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!(
                                "{} tokens · {} turns · {} chats · top backend: {}",
                                format_compact_number(bucket.total_tokens),
                                bucket.turn_count,
                                bucket.session_count,
                                top_backend
                            )),
                    ),
            )
            .child(
                option_pill(("clear-day-filter", 0), "Clear", false, tokens).on_click(cx.listener(
                    |app, _ev, _w, cx| {
                        app.state.settings.selected_day = None;
                        cx.notify();
                    },
                )),
            )
    });

    let calls = div()
        .flex()
        .flex_wrap()
        .gap_3()
        .p_4()
        .child(call_count(
            "Skill calls",
            stats.skill_calls,
            &stats.top_skills,
            tokens,
        ))
        .child(call_count(
            "Subagent calls",
            stats.subagent_calls,
            &[],
            tokens,
        ))
        .child(call_count(
            "MCP tool calls",
            stats.mcp_calls,
            &stats.top_mcp,
            tokens,
        ));

    let show_by_model = settings.profile_show_by_model;
    let active_rows = if show_by_model {
        &stats.by_model
    } else {
        &stats.by_backend
    };

    let breakdown = div()
        .w_full()
        .min_w_0()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Usage breakdown"),
                )
                .child(
                    segmented_group(tokens)
                        .child(
                            segment_pill(("profile-by", 0), "Backend", !show_by_model, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.profile_show_by_model = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            segment_pill(("profile-by", 1), "Model", show_by_model, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.profile_show_by_model = true;
                                    cx.notify();
                                })),
                        ),
                ),
        )
        .child(render_usage_bars(active_rows, show_by_model, tokens));

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_4()
        .child(header)
        .child(
            grouped_card(tokens)
                .child(heatmap)
                .when_some(selected_day_card, |el, card| el.child(card))
                .child(row_divider(tokens))
                .child(totals),
        )
        .child(
            grouped_card(tokens)
                .child(breakdown)
                .child(row_divider(tokens))
                .child(calls),
        )
}

fn metric(label: &'static str, value: String, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(110.0))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(label),
        )
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(value),
        )
}

fn call_count(
    title: &'static str,
    total: u64,
    top: &[NamedCount],
    tokens: &ThemeTokens,
) -> gpui::Div {
    let mut card = metric(title, format_compact_number(total), tokens);
    if !top.is_empty() {
        let mut list = div().flex().flex_col().gap_1().pt_1p5();
        for item in top.iter().take(5) {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(sanitize_single_line(&item.name)),
                    )
                    .child(
                        div()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(item.count.to_string()),
                    ),
            );
        }
        card = card.child(list);
    }

    card
}

fn render_usage_bars(rows: &[UsageRow], by_model: bool, tokens: &ThemeTokens) -> impl IntoElement {
    if rows.is_empty() {
        return div()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child("No usage recorded in this time window.");
    }

    let row_tokens = |r: &UsageRow| {
        r.input_tokens
            .unwrap_or(0)
            .saturating_add(r.output_tokens.unwrap_or(0))
    };
    let mut sorted: Vec<&UsageRow> = rows.iter().collect();
    sorted.sort_by_key(|r| std::cmp::Reverse((row_tokens(r), r.turns)));

    let max_tokens = sorted.iter().map(|r| row_tokens(r)).max().unwrap_or(0);
    let max_turns = sorted.iter().map(|r| r.turns).max().unwrap_or(1).max(1);

    let mut list = div().w_full().min_w_0().flex().flex_col().gap_2p5();
    for row in sorted.into_iter().take(10) {
        let label = if by_model {
            row.model
                .as_deref()
                .map(sanitize_single_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{} (default)", row.backend.as_str()))
        } else {
            row.backend.as_str().to_string()
        };
        let toks = row_tokens(row);
        let frac = if max_tokens > 0 {
            (toks as f32 / max_tokens as f32).clamp(0.02, 1.0)
        } else {
            (row.turns as f32 / max_turns as f32).clamp(0.02, 1.0)
        };
        let (summary, detail_note) = usage_bar_copy(row, toks);

        list = list.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    // Keep the trailing count nowrap inside this flex_wrap row;
                    // wrapping text with min_w_0 in a GPUI flex row collapses to
                    // one character per line and overflows the card.
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_x_2()
                        .gap_y_0p5()
                        .text_xs()
                        .child(
                            div()
                                .min_w_0()
                                .max_w_full()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(summary),
                        ),
                )
                .when_some(detail_note, |el, note| {
                    el.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(note),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .h(px(7.0))
                        .rounded_full()
                        .overflow_hidden()
                        .bg(ThemeTokens::color(tokens.bg_canvas))
                        .child(
                            div()
                                .w(relative(frac))
                                .h_full()
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.accent)),
                        ),
                ),
        );
    }
    list
}

fn usage_bar_copy(row: &UsageRow, tokens: u64) -> (String, Option<&'static str>) {
    let turns = if row.turns == 1 {
        "1 turn".to_string()
    } else {
        format!("{} turns", row.turns)
    };
    if tokens > 0 {
        (
            format!(
                "{} tokens · {} · {}",
                format_compact_number(tokens),
                turns,
                format_cost_micros(row.cost_micros)
            ),
            None,
        )
    } else {
        (turns, Some("Token count unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use super::usage_bar_copy;
    use zeal_protocol::{BackendKind, UsageRow};

    fn row(turns: u64, input: Option<u64>, output: Option<u64>, cost: Option<u64>) -> UsageRow {
        UsageRow {
            backend: BackendKind::Codex,
            provider: None,
            model: None,
            turns,
            incomplete_turns: 0,
            has_gaps: input.is_none() || output.is_none(),
            input_tokens: input,
            cached_tokens: None,
            output_tokens: output,
            cost_micros: cost,
        }
    }

    #[test]
    fn usage_bar_copy_splits_unavailable_tokens_onto_secondary_note() {
        let (summary, note) = usage_bar_copy(&row(2, None, None, None), 0);
        assert_eq!(summary, "2 turns");
        assert_eq!(note, Some("Token count unavailable"));

        let (single, note) = usage_bar_copy(&row(1, None, None, None), 0);
        assert_eq!(single, "1 turn");
        assert_eq!(note, Some("Token count unavailable"));

        let (known, note) = usage_bar_copy(
            &row(14, Some(850_000), Some(250_000), Some(3_420_000)),
            1_100_000,
        );
        assert_eq!(known, "1.1M tokens · 14 turns · $3.42");
        assert_eq!(note, None);
    }
}
