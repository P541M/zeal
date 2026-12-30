use super::{
    disclosure_row, empty_card_row, group_label, grouped_card, inline_search_bar, row_divider,
    section_heading, status_badge,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::SettingsFocus;
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::WorkspaceTrustState;

struct HookStage {
    name: &'static str,
    description: &'static str,
    scope_note: &'static str,
    snippet: &'static str,
}

const HOOK_STAGES: [HookStage; 4] = [
    HookStage {
        name: "pre_tool",
        description: "Runs before a tool call executes. Can inspect inputs or block risky actions.",
        scope_note: "Global or trusted repo",
        snippet: "[pre_tool]\ncommand = \"./scripts/check-tool.sh\"",
    },
    HookStage {
        name: "post_edit",
        description: "Runs after an agent modifies files. Useful for formatting or quick lint checks.",
        scope_note: "Global or trusted repo",
        snippet: "[post_edit]\ncommand = \"cargo fmt --check\"",
    },
    HookStage {
        name: "pre_merge",
        description: "Verification gate executed before merging or applying worktree changes.",
        scope_note: "Global or trusted repo",
        snippet: "[pre_merge]\ncommand = \"cargo test --workspace\"",
    },
    HookStage {
        name: "on_stop",
        description: "Runs when an agent turn or session stops, for cleanup or summary checks.",
        scope_note: "Global or trusted repo",
        snippet: "[on_stop]\ncommand = \"./scripts/on-stop.sh\"",
    },
];

pub(super) fn render_hooks_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let query = settings.hooks_search.trim().to_lowercase();

    let (trust_icon, trust_label, trust_fg, trust_bg, trust_desc) = match app
        .state
        .trust_banner
        .as_ref()
    {
        Some(banner) => {
            let ws = app.state.shown_name(&sanitize_single_line(&banner.workspace_root));
            match banner.state {
                WorkspaceTrustState::Trusted => (
                    Icon::ShieldCheck,
                    "Trusted",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                    format!(
                        "Workspace {ws} matches its hash-pinned trust record. Repo-local hooks may run."
                    ),
                ),
                WorkspaceTrustState::NotRequired => (
                    Icon::ShieldCheck,
                    "No repo hooks",
                    tokens.status_ready_text,
                    tokens.status_ready_bg,
                    format!(
                        "Workspace {ws} has no .zeal/config.toml or .zeal/hooks.toml. Global hooks still apply."
                    ),
                ),
                WorkspaceTrustState::Untrusted => (
                    Icon::ShieldExclamationPoint,
                    "Untrusted",
                    tokens.warning,
                    tokens.status_warning_bg,
                    format!(
                        "Workspace {ws} is untrusted. Project hooks stay inert until hash-pinned trust is granted."
                    ),
                ),
                WorkspaceTrustState::Changed => (
                    Icon::TriangleExclamationPoint,
                    "Changed",
                    tokens.warning,
                    tokens.status_warning_bg,
                    format!(
                        "Repo config changed in {ws} since trust was granted. Project hooks stay inert until re-reviewed."
                    ),
                ),
                WorkspaceTrustState::Invalid => (
                    Icon::TriangleExclamationPoint,
                    "Invalid",
                    tokens.danger,
                    tokens.status_danger_bg,
                    format!(
                        "Project config in {ws} could not be parsed. Project hooks are blocked."
                    ),
                ),
            }
        }
        None => (
            Icon::Info,
            "Unknown",
            tokens.text_secondary,
            tokens.surface_subtle,
            "Workspace trust status has not been reported yet. Project hooks remain inert until trust is verified."
                .to_string(),
        ),
    };

    let filtered: Vec<_> = HOOK_STAGES
        .iter()
        .enumerate()
        .filter(|(_, stage)| {
            query.is_empty()
                || stage.name.to_lowercase().contains(&query)
                || stage.description.to_lowercase().contains(&query)
                || stage.scope_note.to_lowercase().contains(&query)
        })
        .collect();

    let mut stages_card = grouped_card(tokens);
    if filtered.is_empty() {
        stages_card = stages_card.child(empty_card_row(
            Icon::Search,
            "No matching lifecycle stages",
            Some("Try searching for pre_tool, post_edit, pre_merge, or on_stop."),
            tokens,
        ));
    } else {
        for (pos, (idx, stage)) in filtered.into_iter().enumerate() {
            if pos > 0 {
                stages_card = stages_card.child(row_divider(tokens));
            }
            let detail_key = format!("hook:{}", stage.name);
            let is_expanded = settings.is_detail_expanded(&detail_key);
            let detail_key_click = detail_key.clone();

            stages_card = stages_card.child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(200.0))
                                    .flex()
                                    .items_start()
                                    .gap_2p5()
                                    .child(
                                        div().pt(px(2.0)).flex_shrink_0().child(lucide_icon(
                                            Icon::Webhook,
                                            14.0,
                                            tokens.text_secondary,
                                        )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_size(px(font_size::BASE))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .font_family(MONO_FONT)
                                                            .text_color(ThemeTokens::color(
                                                                tokens.text_primary,
                                                            ))
                                                            .child(stage.name),
                                                    )
                                                    .child(status_badge(
                                                        "Supported",
                                                        tokens.text_secondary,
                                                        tokens.surface_subtle,
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(font_size::TRIGGER))
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child(stage.description),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child(stage.scope_note),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        disclosure_row(
                            ("hook-detail-toggle", idx),
                            "Config paths & example",
                            None,
                            is_expanded,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.state.settings.toggle_detail(&detail_key_click);
                            cx.notify();
                        })),
                    )
                    .when(is_expanded, |el| {
                        el.child(
                            div()
                                .mx_3()
                                .mb_2p5()
                                .p_2p5()
                                .rounded(px(radius::CONTROL))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(
                                            "Global: ~/.config/zeal/hooks.toml · Project: <repo>/.zeal/hooks.toml (requires hash-pinned trust; browsing never activates untrusted hooks).",
                                        ),
                                )
                                .child(
                                    div()
                                        .p_2()
                                        .rounded(px(radius::TRIGGER))
                                        .bg(ThemeTokens::color(tokens.bg_code))
                                        .font_family(MONO_FONT)
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(stage.snippet),
                                ),
                        )
                    }),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Hooks & Verification Gates",
            "Lifecycle hooks run from ~/.config/zeal/hooks.toml (global) and <repo>/.zeal/hooks.toml (trusted workspaces only).",
            tokens,
        ))
        .child(inline_search_bar(
            app,
            "hooks-search-input",
            &settings.hooks_search,
            "Filter lifecycle stages by name or description…",
            SettingsFocus::HooksSearch,
            tokens,
            cx,
        ))
        .child(group_label("Workspace trust gate", tokens))
        .child(
            grouped_card(tokens).child(
                div()
                    .px(px(12.0))
                    .py(px(12.0))
                    .flex()
                    .items_start()
                    .gap_2p5()
                    .child(
                        div().pt(px(2.0)).flex_shrink_0().child(lucide_icon(
                            trust_icon,
                            15.0,
                            trust_fg,
                        )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(font_size::BASE))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child("Effective trust status"),
                                    )
                                    .child(status_badge(trust_label, trust_fg, trust_bg)),
                            )
                            .child(
                                div()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(trust_desc),
                            ),
                    ),
            ),
        )
        .child(group_label("Lifecycle stages", tokens))
        .child(stages_card)
}
