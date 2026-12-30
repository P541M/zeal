//! Providers settings page: coding agents on this device and direct API keys.

use super::provider_availability::availability_toggle;
use super::{
    danger_pill, group_label, grouped_card, option_pill, row_divider, section_heading, status_badge,
};
use crate::actions::{PendingConfirmation, sanitize_single_line};
use crate::icons::{Icon, lucide_icon, provider_brand_color, provider_logo};
use crate::models::ProviderBrand;
use crate::settings_model::{SettingsFocus, provider_label};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_core::{ProviderId, ProviderRow, provider_rows};
use zeal_protocol::{
    ApiKeySource, BackendKind, CliAuthMethod, CliSignIn, ClientCommand, LlmProviderKind,
    ProviderHealthEntry, ProviderHealthStatus,
};

fn find_cli_health<'a>(
    health: &'a [ProviderHealthEntry],
    id: &ProviderId,
) -> Option<&'a ProviderHealthEntry> {
    match id {
        ProviderId::Claude => health
            .iter()
            .find(|e| e.backend == BackendKind::Claude && e.acp_agent.is_none()),
        ProviderId::Codex => health
            .iter()
            .find(|e| e.backend == BackendKind::Codex && e.acp_agent.is_none()),
        ProviderId::Acp(agent) => health.iter().find(|e| {
            e.backend == BackendKind::Acp && e.acp_agent.as_deref() == Some(agent.as_str())
        }),
        ProviderId::Native(_) => None,
    }
}

fn provider_brand(id: &ProviderId) -> ProviderBrand {
    match id {
        ProviderId::Claude => ProviderBrand::ClaudeCode,
        ProviderId::Codex => ProviderBrand::Codex,
        ProviderId::Acp(_) => ProviderBrand::Acp,
        ProviderId::Native(LlmProviderKind::Anthropic) => ProviderBrand::Anthropic,
        ProviderId::Native(LlmProviderKind::OpenAi) => ProviderBrand::OpenAi,
        ProviderId::Native(LlmProviderKind::Gemini) => ProviderBrand::Gemini,
    }
}

fn provider_tile(brand: ProviderBrand, app: &ZealGuiApp, tokens: &ThemeTokens) -> gpui::Div {
    let brand_color = provider_brand_color(brand, app.state.theme_mode);
    div()
        .w(px(32.0))
        .h(px(32.0))
        .flex_shrink_0()
        .rounded(px(radius::TILE))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .items_center()
        .justify_center()
        .child(provider_logo(brand, 16.0, brand_color))
}

fn cli_version_text(version: &str) -> String {
    let clean = sanitize_single_line(version);
    if clean.starts_with('v') || clean.starts_with('V') {
        clean
    } else {
        format!("v{clean}")
    }
}

fn cli_status_display(
    row: &ProviderRow,
    health: Option<&ProviderHealthEntry>,
    tokens: &ThemeTokens,
) -> (String, u32, u32, Option<String>) {
    let is_login_cli = matches!(row.id, ProviderId::Claude | ProviderId::Codex);
    let Some(entry) = health else {
        let (fg, bg) = if row.ready {
            (tokens.text_secondary, tokens.surface_subtle)
        } else {
            (tokens.warning, tokens.status_warning_bg)
        };
        let detail = if row.ready {
            Some("Status not checked yet.".to_string())
        } else {
            None
        };
        return (row.ready_text.to_string(), fg, bg, detail);
    };

    if is_login_cli && entry.sign_in_checking {
        return (
            "Checking…".to_string(),
            tokens.text_secondary,
            tokens.surface_subtle,
            entry.detail.as_deref().map(sanitize_single_line),
        );
    }

    match &entry.status {
        ProviderHealthStatus::Unavailable { reason } => (
            "Unavailable".to_string(),
            tokens.danger,
            tokens.status_danger_bg,
            Some(sanitize_single_line(reason)),
        ),
        ProviderHealthStatus::RateLimited { .. } => {
            let detail = entry
                .sign_in
                .map(|s| s.label().to_string())
                .or_else(|| entry.detail.as_deref().map(sanitize_single_line));
            (
                "Rate limited".to_string(),
                tokens.warning,
                tokens.status_warning_bg,
                detail,
            )
        }
        ProviderHealthStatus::ExecutableFound { .. } if !is_login_cli => (
            "Sign-in not verified".to_string(),
            tokens.warning,
            tokens.status_warning_bg,
            entry.detail.as_deref().map(sanitize_single_line),
        ),
        ProviderHealthStatus::Ready if !is_login_cli => (
            "Ready".to_string(),
            tokens.status_ready_text,
            tokens.status_ready_bg,
            entry.detail.as_deref().map(sanitize_single_line),
        ),
        _ => match entry.sign_in {
            Some(CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            }) => (
                "Signed in".to_string(),
                tokens.status_ready_text,
                tokens.status_ready_bg,
                entry
                    .detail
                    .as_deref()
                    .map(sanitize_single_line)
                    .or_else(|| Some("Signed in with subscription".to_string())),
            ),
            Some(CliSignIn::SignedIn {
                method: CliAuthMethod::ApiKey,
            }) => (
                "CLI API key".to_string(),
                tokens.warning,
                tokens.status_warning_bg,
                Some("Billed via API key".to_string()),
            ),
            Some(CliSignIn::SignedIn {
                method: CliAuthMethod::Other,
            }) => (
                "Signed in".to_string(),
                tokens.status_ready_text,
                tokens.status_ready_bg,
                entry.detail.as_deref().map(sanitize_single_line),
            ),
            Some(CliSignIn::Expired) => (
                "Expired".to_string(),
                tokens.danger,
                tokens.status_danger_bg,
                Some("Sign in again to continue using this agent.".to_string()),
            ),
            Some(CliSignIn::SignedOut) => (
                "Not signed in".to_string(),
                tokens.warning,
                tokens.status_warning_bg,
                entry.detail.as_deref().map(sanitize_single_line),
            ),
            Some(CliSignIn::Unknown) | None => (
                "Sign-in not verified".to_string(),
                tokens.warning,
                tokens.status_warning_bg,
                entry.detail.as_deref().map(sanitize_single_line),
            ),
        },
    }
}

fn render_cli_provider_card(
    idx: usize,
    row: &ProviderRow,
    health: Option<&ProviderHealthEntry>,
    locked: bool,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let brand = provider_brand(&row.id);
    let title = sanitize_single_line(&row.id.label());
    let subtitle = match health.and_then(|h| h.cli_version.as_deref()) {
        Some(ver) if !ver.trim().is_empty() => cli_version_text(ver),
        _ => row.ready_text.to_string(),
    };

    let (badge_label, badge_fg, badge_bg, detail) = cli_status_display(row, health, tokens);
    // The row usually names the executable already.
    let show_path =
        health.is_some_and(|entry| detail != entry.detail.as_deref().map(sanitize_single_line));
    let detail = detail.map(|detail| app.state.shown(&detail));
    let login_backend = match row.id {
        ProviderId::Claude => Some(BackendKind::Claude),
        ProviderId::Codex => Some(BackendKind::Codex),
        ProviderId::Acp(_) | ProviderId::Native(_) => None,
    };
    let is_unavailable =
        health.is_some_and(|h| matches!(h.status, ProviderHealthStatus::Unavailable { .. }));
    let entry_sign_in = health.and_then(|h| h.sign_in);
    let can_manage_login = login_backend.is_some() && row.ready && !is_unavailable;
    let is_expanded = can_manage_login
        && login_backend
            .and_then(|b| app.state.provider_login.slot(b))
            .is_some_and(|s| {
                s.expanded || (s.is_active() && s.setup_status().is_none()) || s.confirm_sign_out
            });
    let setup_panel = health.and_then(|entry| {
        crate::views::provider_login::render_cli_setup_panel(
            app,
            entry,
            show_path,
            200 + idx,
            tokens,
            cx,
        )
    });

    let manage_label = if is_expanded {
        "Hide"
    } else if matches!(
        entry_sign_in,
        Some(CliSignIn::SignedOut | CliSignIn::Expired)
    ) {
        "Sign in"
    } else {
        "Manage"
    };

    let action = if let Some(backend) = login_backend.filter(|_| can_manage_login) {
        Some(
            option_pill(
                ("provider-account-toggle", idx),
                manage_label,
                is_expanded,
                tokens,
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.state.provider_login.toggle_expanded(backend);
                cx.notify();
            }))
            .into_any_element(),
        )
    } else if !row.ready || is_unavailable {
        Some(
            option_pill(("provider-setup", idx), "Run setup", false, tokens)
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.open_setup_from_settings();
                    cx.notify();
                }))
                .into_any_element(),
        )
    } else {
        None
    };

    grouped_card(tokens)
        .child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(provider_tile(brand, app, tokens))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(subtitle),
                                ),
                        ),
                )
                .child(availability_toggle(
                    ("provider-switch", idx),
                    row.enabled,
                    locked,
                    row.id.clone(),
                    tokens,
                    cx,
                )),
        )
        .child(row_divider(tokens))
        .child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(status_badge(badge_label, badge_fg, badge_bg))
                                .when_some(detail, |el, text| {
                                    let full = text.clone();
                                    el.child(
                                        div()
                                            .id(("provider-detail", idx))
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(text)
                                            .tooltip(crate::views::text_tooltip(full, tokens)),
                                    )
                                }),
                        )
                        .when_some(action, |el, button| {
                            el.child(div().flex_shrink_0().child(button))
                        }),
                )
                .when_some(setup_panel, |col, panel| col.child(panel))
                .when(is_expanded, |col| {
                    if let Some(backend) = login_backend {
                        col.child(crate::views::provider_login::render_provider_login_panel(
                            app,
                            backend,
                            entry_sign_in,
                            200 + idx,
                            tokens,
                            cx,
                        ))
                    } else {
                        col
                    }
                }),
        )
}

fn header_button(
    id: (&'static str, usize),
    label: &'static str,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(super::super::provider_login::focus_style(tokens))
        .active(|s| s.opacity(0.8))
        .cursor_pointer()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(tokens.surface_button_secondary))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(font_size::BUTTON))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(tokens.text_primary))
        .when(label == "Refresh", |button| {
            button.child(lucide_icon(Icon::RotateCcw, 12.0, tokens.text_secondary))
        })
        .child(label)
}

pub(super) fn render_providers_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let locked = settings.saving_config || settings.config_problem.is_some();
    let health = &app.state.setup.provider_health;
    let rows = provider_rows(
        &app.state.available_backends,
        &settings.provider_keys,
        &settings.parsed_config,
        health,
    );

    let header = div()
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_3()
        .child(div().flex_1().min_w(px(220.0)).child(section_heading(
            "Providers",
            "Coding agents on this device and direct API connections.",
            tokens,
        )))
        .child(
            div()
                .pt_1()
                .px(px(16.0))
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    header_button(("providers-check-updates", 0), "Check for updates", tokens)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::CheckCliUpdates);
                            cx.notify();
                        })),
                )
                .child(
                    header_button(("providers-refresh", 0), "Refresh", tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        }),
                    ),
                ),
        );

    let mut cli_cards = div().flex().flex_col().gap_3();
    for (idx, row) in rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !matches!(r.id, ProviderId::Native(_)))
    {
        let entry = find_cli_health(health, &row.id);
        cli_cards = cli_cards.child(render_cli_provider_card(
            idx, row, entry, locked, app, tokens, cx,
        ));
    }

    let api_providers = [
        (LlmProviderKind::Anthropic, ProviderBrand::Anthropic),
        (LlmProviderKind::OpenAi, ProviderBrand::OpenAi),
        (LlmProviderKind::Gemini, ProviderBrand::Gemini),
    ];

    let mut api_card = grouped_card(tokens);
    for (idx, (provider, brand)) in api_providers.iter().copied().enumerate() {
        if idx > 0 {
            api_card = api_card.child(row_divider(tokens));
        }
        let provider_id = ProviderId::Native(provider);
        let enabled = rows.iter().find(|r| r.id == provider_id).map_or_else(
            || settings.parsed_config.providers.is_enabled(&provider_id),
            |r| r.enabled,
        );
        let source = settings
            .provider_keys
            .iter()
            .find(|k| k.provider == provider)
            .map_or(ApiKeySource::None, |k| k.source);
        let (badge_label, badge_fg, badge_bg) = match source {
            ApiKeySource::Keychain => {
                ("Keychain", tokens.status_ready_text, tokens.status_ready_bg)
            }
            ApiKeySource::Environment => (
                "Environment",
                tokens.status_ready_text,
                tokens.status_ready_bg,
            ),
            ApiKeySource::None => (
                "Not configured",
                tokens.text_secondary,
                tokens.surface_subtle,
            ),
        };
        let entering = settings
            .api_key_entry
            .as_ref()
            .filter(|e| e.provider == provider);

        api_card = api_card.child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(170.0))
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(provider_tile(brand, app, tokens))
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
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(font_size::BASE))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ThemeTokens::color(
                                                            tokens.text_primary,
                                                        ))
                                                        .child(provider_label(provider)),
                                                )
                                                .child(status_badge(
                                                    badge_label,
                                                    badge_fg,
                                                    badge_bg,
                                                )),
                                        )
                                        .when(source == ApiKeySource::Environment, |col| {
                                            col.child(
                                                div()
                                                    .text_size(px(font_size::TRIGGER))
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child(
                                                        "Environment variable takes precedence over a stored key.",
                                                    ),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    option_pill(
                                        ("set-key", idx),
                                        "Set Key",
                                        entering.is_some(),
                                        tokens,
                                    )
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.state.settings.begin_api_key_entry(provider);
                                        cx.notify();
                                    })),
                                )
                                .when(source != ApiKeySource::None, |row| {
                                    row.child(
                                        danger_pill(
                                            ("del-key", idx),
                                            if source == ApiKeySource::Environment {
                                                "Remove stored"
                                            } else {
                                                "Remove"
                                            },
                                            tokens,
                                        )
                                        .on_click(cx.listener(
                                            move |app, _ev, _w, cx| {
                                                app.state.request_confirmation(
                                                    PendingConfirmation::DeleteProviderApiKey {
                                                        provider,
                                                    },
                                                );
                                                cx.notify();
                                            },
                                        )),
                                    )
                                })
                                .child(availability_toggle(
                                    ("provider-api-switch", idx),
                                    enabled,
                                    locked,
                                    provider_id,
                                    tokens,
                                    cx,
                                )),
                        ),
                )
                .when_some(entering, |card, entry| {
                    let masked = entry.masked();
                    let count = entry.char_count();
                    let input_focused = settings.focus == SettingsFocus::ApiKey(provider);
                    card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pt_1()
                            .child(
                                div()
                                    .id(("api-key-input", idx))
                                    .cursor_text()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(32.0))
                                    .px_2p5()
                                    .rounded(px(radius::CONTROL))
                                    .border_1()
                                    .border_color(ThemeTokens::color(if input_focused {
                                        tokens.border_focus
                                    } else {
                                        tokens.border_hairline
                                    }))
                                    .bg(ThemeTokens::color(tokens.surface_input_subtle))
                                    .flex()
                                    .items_center()
                                    .text_size(px(font_size::TRIGGER))
                                    .font_family(MONO_FONT)
                                    .text_color(ThemeTokens::color(if count == 0 {
                                        tokens.text_muted
                                    } else {
                                        tokens.text_primary
                                    }))
                                    .when(input_focused && count == 0, |row| {
                                        row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                    })
                                    .child(
                                        div().min_w_0().truncate().child(if count == 0 {
                                            "Type or paste API key (masked)…".to_string()
                                        } else {
                                            format!("{masked} ({count} chars)")
                                        }),
                                    )
                                    .when(input_focused && count > 0, |row| {
                                        row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                    })
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.state.settings.focus = SettingsFocus::ApiKey(provider);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                option_pill(("save-key", idx), "Save", true, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.submit_api_key(cx);
                                    }),
                                ),
                            )
                            .child(
                                option_pill(("cancel-key", idx), "Cancel", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.cancel_api_key_entry();
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                }),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(header)
        .when(health.is_empty(), |col| {
            col.child(
                div()
                    .px(px(16.0))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(lucide_icon(Icon::Info, 13.0, tokens.text_muted))
                    .child("Agent status has not been probed yet. Click Refresh to check."),
            )
        })
        .child(cli_cards)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(group_label("Direct API providers", tokens))
                .child(
                    div()
                        .px(px(16.0))
                        .pb_1()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(
                            "Uses your own API key stored in the OS keychain. Requests are billed directly by the provider.",
                        ),
                ),
        )
        .child(api_card)
}
