//! Profile & Activity dashboard inside Settings: 7x13+ interactive token
//! heatmap with hover tooltips & click-to-filter, streak counter, 7d/30d/90d/All
//! range switcher, Skill/Subagent/MCP counters, and By-Backend / By-Model bars.

use crate::actions::sanitize_single_line;
use crate::settings_model::{
    PROFILE_RANGES, WEEKDAY_LABELS, format_compact_number, format_cost_micros, tooltip_for_bucket,
};
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div, prelude::*, px,
};
use zeal_protocol::{ClientCommand, NamedCount, UsageRow};

/// Small GPUI view rendered inside hover tooltips for heatmap cells.
struct TextTooltip {
    text: String,
    bg: u32,
    border: u32,
    fg: u32,
}

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(ThemeTokens::color(self.border))
            .bg(ThemeTokens::color(self.bg))
            .text_xs()
            .text_color(ThemeTokens::color(self.fg))
            .child(self.text.clone())
    }
}

pub(crate) fn render_profile_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let compact = app.state.appearance.density.is_compact();
    let active_days = settings.profile_days;

    let mut range_bar = div().flex().items_center().gap_1();
    for (idx, &(days, label)) in PROFILE_RANGES.iter().enumerate() {
        let selected = active_days == days;
        range_bar = range_bar.child(
            div()
                .id(("profile-range", idx))
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .text_xs()
                .bg(ThemeTokens::color(if selected {
                    tokens.accent
                } else {
                    tokens.bg_pill
                }))
                .text_color(ThemeTokens::color(if selected {
                    tokens.bg_canvas
                } else {
                    tokens.text_secondary
                }))
                .child(label)
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.settings.profile_days = days;
                    app.send(ClientCommand::GetProfileStats { days });
                    cx.notify();
                })),
        );
    }

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Profile & Activity"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Computed locally from your SQLite event and usage ledger."),
                ),
        )
        .child(
            div().flex().items_center().gap_2().child(range_bar).child(
                div()
                    .id("profile-refresh")
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_pill))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Refresh")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        let days = app.state.settings.profile_days;
                        app.send(ClientCommand::GetProfileStats { days });
                        cx.notify();
                    })),
            ),
        );

    let Some(stats) = &settings.profile_stats else {
        return div().flex().flex_col().gap_3().child(header).child(
            div()
                .p_4()
                .rounded_lg()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.bg_surface))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Loading profile statistics…"),
        );
    };

    let streak_label = if stats.streak_days == 1 {
        "1 day".to_string()
    } else {
        format!("{} days", stats.streak_days)
    };

    let kpi_strip = div()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(kpi_card(
            "Tokens Used",
            format_compact_number(stats.total_tokens),
            tokens,
            compact,
        ))
        .child(kpi_card(
            "Turns",
            stats.total_turns.to_string(),
            tokens,
            compact,
        ))
        .child(kpi_card(
            "Est. Cost",
            format_cost_micros(stats.total_cost_micros),
            tokens,
            compact,
        ))
        .child(kpi_card("Active Streak", streak_label, tokens, compact));

    let grid = settings.heatmap_grid();
    let selected_day = settings.selected_day.clone();
    let cell_px = if compact { 11.0 } else { 13.0 };

    let mut weekday_col = div().flex().flex_col().gap(px(3.0)).pr_1p5();
    for label in WEEKDAY_LABELS {
        weekday_col = weekday_col.child(
            div()
                .h(px(cell_px))
                .flex()
                .items_center()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(label),
        );
    }

    let mut weeks_row = div()
        .id("profile-heatmap-scroll")
        .flex_1()
        .min_w_0()
        .overflow_x_scroll()
        .flex()
        .flex_row()
        .gap(px(3.0));

    let tip_bg = tokens.bg_surface_elevated;
    let tip_border = tokens.border_hairline;
    let tip_fg = tokens.text_primary;

    for (week_idx, week) in grid.weeks.iter().enumerate() {
        let mut col = div().flex().flex_col().gap(px(3.0));
        for (day_idx, maybe_bucket) in week.iter().enumerate() {
            let cell_id = week_idx * 7 + day_idx;
            match maybe_bucket {
                None => {
                    col = col.child(
                        div()
                            .w(px(cell_px))
                            .h(px(cell_px))
                            .rounded(px(2.0))
                            .bg(ThemeTokens::color(tokens.bg_canvas)),
                    );
                }
                Some(bucket) => {
                    let is_selected = selected_day.as_deref() == Some(bucket.day.as_str());
                    let day_key = bucket.day.clone();
                    let tip_text = tooltip_for_bucket(bucket);
                    let fill = tokens.heatmap_color(bucket.intensity);
                    col = col.child(
                        div()
                            .id(("hm-cell", cell_id))
                            .cursor_pointer()
                            .w(px(cell_px))
                            .h(px(cell_px))
                            .rounded(px(2.0))
                            .bg(ThemeTokens::color(fill))
                            .when(is_selected, |el| {
                                el.border_1()
                                    .border_color(ThemeTokens::color(tokens.text_primary))
                            })
                            .tooltip(move |_w, cx| {
                                let text = tip_text.clone();
                                cx.new(|_| TextTooltip {
                                    text,
                                    bg: tip_bg,
                                    border: tip_border,
                                    fg: tip_fg,
                                })
                                .into()
                            })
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
        .text_color(ThemeTokens::color(tokens.text_muted))
        .child("Less");
    for level in 0..=4u8 {
        legend = legend.child(
            div()
                .w(px(10.0))
                .h(px(10.0))
                .rounded(px(2.0))
                .bg(ThemeTokens::color(tokens.heatmap_color(level))),
        );
    }
    legend = legend.child("More");

    let range_span = match (stats.daily_heatmap.first(), stats.daily_heatmap.last()) {
        (Some(first), Some(last)) => format!(
            "{} to {}",
            sanitize_single_line(&first.day),
            sanitize_single_line(&last.day)
        ),
        _ => "No activity recorded yet".to_string(),
    };

    let heatmap_card = div()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Token Contribution Heatmap"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(range_span),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .child(weekday_col)
                .child(weeks_row),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Click any square to inspect that day."),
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
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(ThemeTokens::color(tokens.accent))
            .bg(ThemeTokens::color(tokens.accent_soft))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(format!("Day Filter: {}", sanitize_single_line(&bucket.day))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!(
                                "{} tokens · {} turns · {} sessions · top backend: {}",
                                format_compact_number(bucket.total_tokens),
                                bucket.turn_count,
                                bucket.session_count,
                                top_backend
                            )),
                    ),
            )
            .child(
                div()
                    .id("clear-day-filter")
                    .cursor_pointer()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Clear")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.settings.selected_day = None;
                        cx.notify();
                    })),
            )
    });

    let invocation_cards = div()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(invocation_card(
            "Skill Calls",
            stats.skill_calls,
            &stats.top_skills,
            tokens,
        ))
        .child(invocation_card(
            "Subagent Calls",
            stats.subagent_calls,
            &[],
            tokens,
        ))
        .child(invocation_card(
            "MCP Tool Calls",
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

    let breakdown_card = div()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Token Breakdown"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id("profile-by-backend")
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .text_xs()
                                .bg(ThemeTokens::color(if !show_by_model {
                                    tokens.accent_soft
                                } else {
                                    tokens.bg_pill
                                }))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("By Backend")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.profile_show_by_model = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id("profile-by-model")
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .text_xs()
                                .bg(ThemeTokens::color(if show_by_model {
                                    tokens.accent_soft
                                } else {
                                    tokens.bg_pill
                                }))
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("By Model")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.profile_show_by_model = true;
                                    cx.notify();
                                })),
                        ),
                ),
        )
        .child(render_usage_bars(active_rows, show_by_model, tokens));

    div()
        .flex()
        .flex_col()
        .gap(px(if compact { 8.0 } else { 12.0 }))
        .child(header)
        .child(kpi_strip)
        .child(heatmap_card)
        .when_some(selected_day_card, |el, card| el.child(card))
        .child(invocation_cards)
        .child(breakdown_card)
}

fn kpi_card(label: &str, value: String, tokens: &ThemeTokens, compact: bool) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(110.0))
        .p(px(if compact { 8.0 } else { 10.0 }))
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(value),
        )
}

fn invocation_card(
    title: &str,
    total: u64,
    top: &[NamedCount],
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let mut card = div()
        .flex_1()
        .min_w(px(160.0))
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_surface))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(format_compact_number(total)),
        );

    if !top.is_empty() {
        let mut list = div().flex().flex_col().gap_0p5().pt_1();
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
                            .text_color(ThemeTokens::color(tokens.text_muted))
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
            .text_color(ThemeTokens::color(tokens.text_muted))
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

    let mut list = div().flex().flex_col().gap_2();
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
            (toks as f32 / max_tokens as f32).clamp(0.03, 1.0)
        } else {
            (row.turns as f32 / max_turns as f32).clamp(0.03, 1.0)
        };
        let bar_px = (frac * 220.0).round();
        let detail = if toks > 0 {
            format!(
                "{} tokens · {} turns · {}",
                format_compact_number(toks),
                row.turns,
                format_cost_micros(row.cost_micros)
            )
        } else {
            format!("{} turns (token count unavailable)", row.turns)
        };

        list = list.child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .truncate()
                                .child(label),
                        )
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(detail),
                        ),
                )
                .child(
                    div()
                        .w(px(220.0))
                        .h(px(7.0))
                        .rounded_sm()
                        .bg(ThemeTokens::color(tokens.bg_pill))
                        .child(
                            div()
                                .w(px(bar_px))
                                .h_full()
                                .rounded_sm()
                                .bg(ThemeTokens::color(tokens.accent)),
                        ),
                ),
        );
    }
    list
}
