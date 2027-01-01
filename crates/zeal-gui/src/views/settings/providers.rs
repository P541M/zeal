//! Providers settings page: installed coding agents with account branch cards,
//! lightweight available agents list, and compact direct API connections.

use super::provider_availability::availability_toggle;
use super::{danger_pill, group_label, grouped_card, option_pill, row_divider, section_heading};
use crate::actions::{PendingConfirmation, sanitize_single_line};
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon, provider_brand_color, provider_logo};
use crate::models::ProviderBrand;
use crate::provider_login::{
    account_quota_detail, account_subtitle, cli_recovery_copy, format_relative_age,
    format_reset_time, provider_model_summary, quota_window_accessible_text,
};
use crate::settings_model::{SettingsFocus, SettingsSection, provider_label};
use crate::theme::{ThemeMode, ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar};
use gpui::{
    Animation, AnimationExt, Context, FontWeight, IntoElement, ParentElement, Styled, anchored,
    deferred, div, point, prelude::*, px,
};
use zeal_core::{ProviderId, ProviderRow, account_folder, provider_rows};
use zeal_protocol::{
    ApiKeySource, BackendKind, CliInstallState, CliSignIn, ClientCommand, LlmProviderKind,
    ProviderAccountInfo, ProviderHealthEntry, ProviderHealthStatus, ProviderLoginMethod,
    ProviderQuotaWindow,
};

const NARROW_LAYOUT_WIDTH: f32 = 840.0;
const QUOTA_TRACK_WIDTH: f32 = 72.0;

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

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

fn find_native_health(
    health: &[ProviderHealthEntry],
    provider: LlmProviderKind,
) -> Option<&ProviderHealthEntry> {
    health
        .iter()
        .find(|e| e.backend == BackendKind::Native && e.llm_provider == Some(provider))
}

fn cli_display_title(id: &ProviderId) -> String {
    match id {
        ProviderId::Acp(agent) => crate::models::acp_agent_display_name(agent),
        other => other.label(),
    }
}

fn cli_sort_key(id: &ProviderId) -> (u8, String) {
    match id {
        ProviderId::Claude => (0, String::new()),
        ProviderId::Codex => (1, String::new()),
        ProviderId::Acp(agent) => {
            let (rank, name) = crate::models::acp_agent_sort_key(agent);
            (2 + rank, name)
        }
        ProviderId::Native(_) => (9, id.label().to_ascii_lowercase()),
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

fn compact_key_tile(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w(px(28.0))
        .h(px(28.0))
        .flex_shrink_0()
        .rounded(px(radius::TILE))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .items_center()
        .justify_center()
        .child(lucide_icon(Icon::KeyRound, 14.0, tokens.text_secondary))
}

fn cli_version_text(version: &str) -> String {
    let clean = sanitize_single_line(version);
    if clean.starts_with('v') || clean.starts_with('V') {
        clean
    } else {
        format!("v{clean}")
    }
}

fn header_version_text(health: Option<&ProviderHealthEntry>) -> Option<String> {
    let entry = health?;
    let current = entry
        .cli_version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(cli_version_text);
    let update = entry
        .setup
        .as_ref()
        .filter(|s| s.state == CliInstallState::UpdateAvailable)
        .and_then(|s| s.latest_version.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(cli_version_text);
    match (current, update) {
        (Some(cur), Some(latest)) => Some(format!("{cur} · {latest} available")),
        (Some(cur), None) => Some(cur),
        (None, Some(latest)) => Some(format!("{latest} available")),
        (None, None) => None,
    }
}

fn avatar_fill(tone: u8, mode: ThemeMode) -> u32 {
    let dark = [
        0x35324BFF, 0x263B37FF, 0x28354AFF, 0x423526FF, 0x442C2EFF, 0x3A3229FF, 0x2E3B42FF,
        0x3B2F44FF,
    ];
    let light = [
        0xE8E5F8FF, 0xDFF1ECFF, 0xDFEAF9FF, 0xF5EAD8FF, 0xF6E1E2FF, 0xF1E8DDFF, 0xE1EFF3FF,
        0xEFE3F6FF,
    ];
    let palette = match mode {
        ThemeMode::Dark => &dark,
        ThemeMode::Light => &light,
    };
    palette[(tone as usize) % palette.len()]
}

fn account_avatar(
    account: &ProviderAccountInfo,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
) -> gpui::Div {
    let initial = account
        .avatar_initial
        .filter(|_| !app.state.privacy_mode())
        .unwrap_or('A')
        .to_string();
    let circle = div()
        .w(px(20.0))
        .h(px(20.0))
        .flex_shrink_0()
        .rounded_full()
        .bg(ThemeTokens::color(avatar_fill(
            account.avatar_tone,
            app.state.theme_mode,
        )))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(tokens.text_primary))
        .child(initial);

    if account.in_use {
        // Mirrors the approved 1px accent ring with 2px offset around the 20px avatar.
        div()
            .flex_shrink_0()
            .p(px(2.0))
            .rounded_full()
            .border_1()
            .border_color(ThemeTokens::color(tokens.accent))
            .child(circle)
    } else {
        div()
            .flex_shrink_0()
            .p(px(2.0))
            .rounded_full()
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_hairline))
            .child(circle)
    }
}

fn render_quota_readout(
    windows: &[ProviderQuotaWindow],
    now_unix: i64,
    id_base: usize,
    tokens: &ThemeTokens,
) -> gpui::Div {
    let mut col = div().flex().flex_col().gap(px(4.0)).flex_shrink_0();
    for (w_idx, window) in windows.iter().take(4).enumerate() {
        let pct = window.used_percent.min(100);
        let fill_w = (QUOTA_TRACK_WIDTH * f32::from(pct) / 100.0).clamp(0.0, QUOTA_TRACK_WIDTH);
        let tip = quota_window_accessible_text(window, now_unix);
        col = col.child(
            div()
                .id(("provider-quota-row", id_base * 10 + w_idx))
                .flex()
                .items_center()
                .gap(px(8.0))
                .tooltip(crate::views::text_tooltip(tip, tokens))
                .child(
                    div()
                        .w(px(if windows.iter().any(|w| w.label.len() > 8) {
                            110.
                        } else {
                            46.
                        }))
                        .truncate()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(sanitize_single_line(&window.label)),
                )
                .child(
                    div()
                        .w(px(QUOTA_TRACK_WIDTH))
                        .h(px(3.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(ThemeTokens::color(tokens.surface_subtle))
                        .overflow_hidden()
                        .child(
                            div()
                                .w(px(fill_w))
                                .h(px(3.0))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.accent)),
                        ),
                )
                .child(
                    div()
                        .w(px(56.0))
                        .text_right()
                        .whitespace_nowrap()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!("{pct}% used")),
                ),
        );
    }
    col
}

fn render_account_menu(
    provider_id: ProviderId,
    account_idx: usize,
    login_backend: Option<BackendKind>,
    id_salt: usize,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let menu_key = (provider_id, account_idx);
    let open = app.provider_account_menu.as_ref() == Some(&menu_key);
    let toggle_key = menu_key.clone();

    let trigger = div()
        .id(("provider-account-menu-btn", id_salt))
        .tab_index(0)
        .focus(super::super::provider_login::focus_style(tokens))
        .cursor_pointer()
        .w(px(24.0))
        .h(px(24.0))
        .flex_shrink_0()
        .rounded(px(radius::CONTROL))
        .flex()
        .items_center()
        .justify_center()
        .when(open, |el| el.bg(ThemeTokens::color(tokens.surface_subtle)))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
        .tooltip(crate::views::text_tooltip(
            "Account actions".to_string(),
            tokens,
        ))
        .child(lucide_icon(Icon::Ellipsis, 14.0, tokens.text_secondary))
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            cx.stop_propagation();
            app.settings_menu = None;
            app.provider_account_menu = (!open).then_some(toggle_key.clone());
            cx.notify();
        }));

    let wrap = div().relative().flex_shrink_0().child(trigger);
    if !open {
        return wrap;
    }

    let item = |id: (&'static str, usize), label: &'static str, danger: bool| {
        div()
            .id(id)
            .tab_index(0)
            .focus(super::super::provider_login::focus_style(tokens))
            .cursor_pointer()
            .w_full()
            .px_2p5()
            .py_1p5()
            .rounded(px(radius::ROW))
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(if danger {
                tokens.danger
            } else {
                tokens.text_primary
            }))
            .child(label)
    };

    let mut menu = div()
        .id(("provider-account-menu-list", id_salt))
        .w(px(156.0))
        .occlude()
        .rounded(px(radius::POPOVER))
        .p_1()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_md()
        .flex()
        .flex_col()
        .gap_0p5();

    if let Some(backend) = login_backend {
        menu = menu.child(
            item(("provider-menu-reconnect", id_salt), "Reconnect", false).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.dismiss_settings_menus();
                    let sid = app.state.active_session_id.clone();
                    app.state.provider_login.start_login(
                        backend,
                        ProviderLoginMethod::Browser,
                        sid,
                        None,
                    );
                    app.flush_provider_login_commands();
                    cx.notify();
                },
            )),
        );
    }

    menu = menu.child(
        item(("provider-menu-refresh", id_salt), "Refresh status", false).on_click(cx.listener(
            |app, _ev, _w, cx| {
                cx.stop_propagation();
                app.dismiss_settings_menus();
                app.send(ClientCommand::CheckProviderHealth);
                cx.notify();
            },
        )),
    );

    if let Some(backend) = login_backend {
        menu = menu.child(
            item(("provider-menu-signout", id_salt), "Sign out", true).on_click(cx.listener(
                move |app, _ev, window, cx| {
                    cx.stop_propagation();
                    app.dismiss_settings_menus();
                    app.state
                        .provider_login
                        .request_sign_out_confirm(backend, None);
                    app.sign_out_cancel_focus.focus(window);
                    cx.notify();
                },
            )),
        );
    }

    wrap.child(
        deferred(
            anchored()
                .offset(point(px(-132.0), px(28.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(
                    menu.with_animation(
                        ("provider-account-menu-anim", id_salt),
                        Animation::new(popup_duration(app.state.appearance.reduced_motion))
                            .with_easing(ease_out_cubic),
                        |el, t| el.opacity(t),
                    ),
                ),
        )
        .with_priority(2),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_account_branch_row(
    provider_id: &ProviderId,
    login_backend: Option<BackendKind>,
    card_idx: usize,
    account_idx: usize,
    is_last: bool,
    narrow: bool,
    now_unix: i64,
    account: &ProviderAccountInfo,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let salt = card_idx * 100 + account_idx;
    let divider_color = ThemeTokens::color(tokens.border_subtle);
    let identity = app
        .state
        .shown_name(&sanitize_single_line(&account.masked_identity));
    let subtitle = sanitize_single_line(&account_subtitle(account));
    let quota_detail = account_quota_detail(account, now_unix).map(|d| sanitize_single_line(&d));
    let has_windows = !account.quota_windows.is_empty();

    // Curved 1px branch elbow centered under the 32px provider logo slot (x = 15px)
    // ending just before the 20px avatar's vertical center; the last elbow terminates here.
    let connector = div()
        .w(px(36.0))
        .flex_shrink_0()
        .relative()
        .child(
            div()
                .absolute()
                .left(px(15.0))
                .top(px(0.0))
                .w(px(17.0))
                .h(px(29.0))
                .border_l_1()
                .border_b_1()
                .rounded_bl(px(9.0))
                .border_color(divider_color),
        )
        .when(!is_last, |el| {
            el.child(
                div()
                    .absolute()
                    .left(px(15.0))
                    .top(px(20.0))
                    .bottom(px(0.0))
                    .w(px(1.0))
                    .bg(divider_color),
            )
        });

    let identity_block = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(identity),
                )
                .when(account.in_use, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.accent_text))
                            .child("In use"),
                    )
                }),
        )
        .child(
            div()
                .truncate()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(subtitle),
        )
        .when_some(quota_detail, |col, detail| {
            col.child(
                div()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(detail),
            )
        });

    let menu = render_account_menu(
        provider_id.clone(),
        account_idx,
        login_backend,
        salt,
        app,
        tokens,
        cx,
    );

    let right_controls = div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(10.0))
        .when(!narrow && has_windows, |el| {
            el.child(render_quota_readout(
                &account.quota_windows,
                now_unix,
                salt,
                tokens,
            ))
        })
        .child(menu);

    div().w_full().flex().child(connector).child(
        div()
            .flex_1()
            .min_w_0()
            .pt(px(16.0))
            .pb(px(if is_last { 12.0 } else { 10.0 }))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_start()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .pt(px(1.0))
                                    .flex_shrink_0()
                                    .child(account_avatar(account, app, tokens)),
                            )
                            .child(identity_block),
                    )
                    .child(right_controls),
            )
            .when(narrow && has_windows, |col| {
                col.child(div().pl(px(36.0)).child(render_quota_readout(
                    &account.quota_windows,
                    now_unix,
                    salt,
                    tokens,
                )))
            }),
    )
}

fn footer_ghost_action(
    id: (&'static str, usize),
    icon: Icon,
    label: String,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(super::super::provider_login::focus_style(tokens))
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded(px(radius::CONTROL))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(font_size::TRIGGER))
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(lucide_icon(icon, 12.0, tokens.text_secondary))
        .child(label)
}

#[allow(clippy::too_many_arguments)]
fn render_installed_provider_card(
    idx: usize,
    row: &ProviderRow,
    health: Option<&ProviderHealthEntry>,
    locked: bool,
    narrow: bool,
    now_unix: i64,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let brand = provider_brand(&row.id);
    let title = sanitize_single_line(&cli_display_title(&row.id));
    let version = header_version_text(health);
    let login_backend = match row.id {
        ProviderId::Claude => Some(BackendKind::Claude),
        ProviderId::Codex => Some(BackendKind::Codex),
        ProviderId::Acp(_) | ProviderId::Native(_) => None,
    };
    let paired_api = match row.id {
        ProviderId::Claude => Some(LlmProviderKind::Anthropic),
        ProviderId::Codex => Some(LlmProviderKind::OpenAi),
        ProviderId::Acp(_) | ProviderId::Native(_) => None,
    };
    let entry_sign_in = health.and_then(|h| h.sign_in);
    let sign_in_checking = health.is_some_and(|h| h.sign_in_checking);
    let accounts: &[ProviderAccountInfo] = health.map_or(&[], |h| h.accounts.as_slice());
    let show_branch = !accounts.is_empty()
        && !matches!(
            entry_sign_in,
            Some(CliSignIn::SignedOut | CliSignIn::Expired)
        );
    let slot = login_backend.and_then(|b| app.state.provider_login.slot(b));
    // A flow of a named account must not hide the default account's sign-in.
    let named_flow = slot.is_some_and(|s| {
        if s.confirm_sign_out {
            s.confirm_account.is_some()
        } else {
            s.status.as_ref().is_some_and(|st| st.account.is_some())
        }
    });
    let login_flow_visible = slot.is_some_and(|s| {
        (s.is_active() && s.setup_status().is_none())
            || s.confirm_sign_out
            || s.status.as_ref().is_some_and(|st| {
                !st.action.is_setup()
                    && !(st.account.is_none()
                        && st.phase == zeal_protocol::ProviderLoginPhase::Succeeded
                        && st.action == zeal_protocol::ProviderLoginAction::SignIn
                        && matches!(
                            entry_sign_in,
                            Some(CliSignIn::SignedOut | CliSignIn::Expired)
                        ))
            })
    });
    let show_inline_recovery =
        login_backend.is_some() && !show_branch && (!login_flow_visible || named_flow);
    let named_accounts = login_backend.map(|backend| {
        render_named_accounts(idx, backend, health, locked, now_unix, app, tokens, cx)
    });

    let catalogs = app.state.default_provider_models();
    let model_names = catalogs
        .iter()
        .find(|p| match &row.id {
            ProviderId::Claude => p.backend == BackendKind::Claude,
            ProviderId::Codex => p.backend == BackendKind::Codex,
            ProviderId::Acp(agent) => agent == "agy" && p.backend == BackendKind::Acp,
            _ => false,
        })
        .and_then(|p| match &p.catalog {
            zeal_protocol::ModelCatalog::Live { models }
            | zeal_protocol::ModelCatalog::Stale { models }
                if !models.is_empty() =>
            {
                Some(
                    models
                        .iter()
                        .map(|m| sanitize_single_line(&m.display_name))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
            _ => None,
        });
    let model_line = provider_model_summary(&row.id, &app.state.settings.parsed_config, &catalogs)
        .or_else(|| {
            if health.is_none() {
                Some("Status not checked yet".to_string())
            } else if login_backend.is_none() {
                Some("Installed · Sign-in managed by agent CLI".to_string())
            } else {
                None
            }
        });

    let setup_panel = health.and_then(|entry| {
        crate::views::provider_login::render_cli_setup_panel(
            app,
            entry,
            false,
            200 + idx,
            tokens,
            cx,
        )
    });

    // Contextual header action: Update when available, or quick link to Agent behavior settings.
    // All provider cards stay fully expanded — no collapse/expand toggle in the header.
    let update_action = health.and_then(|entry| {
        let setup = entry.setup.as_ref()?;
        let backend = login_backend?;
        if setup.state == CliInstallState::UpdateAvailable && setup.runnable {
            let cmd = setup.command.clone()?;
            let busy = entry.sign_in_checking
                || app
                    .state
                    .provider_login
                    .slot(backend)
                    .is_some_and(|s| s.is_active());
            return Some(
                option_pill(("provider-hdr-update", idx), "Update", false, tokens)
                    .when(busy, |el| el.opacity(0.5))
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.provider_login.start_setup(backend, cmd.clone());
                            app.flush_provider_login_commands();
                            cx.notify();
                        }))
                    })
                    .into_any_element(),
            );
        }
        None
    });

    let header_action = if let Some(update_btn) = update_action {
        Some(update_btn)
    } else {
        Some(
            div()
                .id(("provider-hdr-settings", idx))
                .tab_index(0)
                .focus(super::super::provider_login::focus_style(tokens))
                .cursor_pointer()
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(radius::CONTROL))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .tooltip(crate::views::text_tooltip(
                    "Agent behavior settings".to_string(),
                    tokens,
                ))
                .child(lucide_icon(
                    Icon::SlidersHorizontal,
                    14.0,
                    tokens.text_secondary,
                ))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.select_settings_section(SettingsSection::Agents, cx);
                }))
                .into_any_element(),
        )
    };

    let header = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(12.0))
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
                                .items_baseline()
                                .gap(px(8.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(title),
                                )
                                .when_some(version, |row, ver| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(ver),
                                    )
                                }),
                        )
                        .when_some(model_line, |col, line| {
                            col.child(
                                div()
                                    .id(("provider-models", idx))
                                    .when_some(model_names, |el, names| {
                                        el.tooltip(crate::views::text_tooltip(names, tokens))
                                    })
                                    .truncate()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(sanitize_single_line(&line)),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(10.0))
                .when_some(header_action, |row, action| row.child(action))
                .child(availability_toggle(
                    ("provider-switch", idx),
                    row.enabled,
                    locked,
                    row.id.clone(),
                    tokens,
                    cx,
                )),
        );

    let branch = if show_branch {
        let mut branch = div().w_full().flex().flex_col();
        for (a_idx, account) in accounts.iter().enumerate() {
            branch = branch.child(render_account_branch_row(
                &row.id,
                login_backend,
                idx,
                a_idx,
                a_idx + 1 == accounts.len(),
                narrow,
                now_unix,
                account,
                app,
                tokens,
                cx,
            ));
        }
        Some(branch)
    } else {
        None
    };

    let freshness_label = health
        .map(|h| {
            format!(
                "Updated {}",
                format_relative_age(h.last_checked_at, now_unix)
            )
        })
        .unwrap_or_else(|| "Not checked".to_string());

    let footer = div()
        .w_full()
        .pt(px(12.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .when_some(login_backend, |left, backend| {
                    left.child(
                        footer_ghost_action(
                            ("provider-add-account", idx),
                            Icon::Plus,
                            "Add account".to_string(),
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.settings.begin_account_form(backend);
                            cx.notify();
                        })),
                    )
                })
                .when_some(paired_api, |left, api_provider| {
                    left.child(
                        footer_ghost_action(
                            ("provider-add-api-key", idx),
                            Icon::Plus,
                            "Add API key".to_string(),
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.settings.begin_api_key_entry(api_provider);
                            cx.notify();
                        })),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(freshness_label),
                )
                .child(
                    div()
                        .id(("provider-card-refresh", idx))
                        .tab_index(0)
                        .focus(super::super::provider_login::focus_style(tokens))
                        .cursor_pointer()
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(radius::CONTROL))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .tooltip(crate::views::text_tooltip(
                            "Refresh provider status".to_string(),
                            tokens,
                        ))
                        .child(lucide_icon(Icon::RotateCcw, 12.0, tokens.text_secondary))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        })),
                ),
        );

    let acp_detail = match &row.id {
        ProviderId::Acp(agent) if agent != "agy" => {
            let protocol = crate::models::acp_agent_protocol_detail(agent);
            let detail_text = match health.and_then(|h| h.detail.as_deref()) {
                Some(d) if !d.trim().is_empty() => {
                    format!("{protocol} · {}", app.state.shown(&sanitize_single_line(d)))
                }
                _ => protocol.to_string(),
            };
            Some(
                div()
                    .w_full()
                    .min_w_0()
                    .pt(px(10.0))
                    .pb(px(6.0))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(detail_text),
            )
        }
        _ => None,
    };

    let recovery_row = if show_inline_recovery {
        login_backend.map(|backend| {
            let (msg, primary_label) = cli_recovery_copy(entry_sign_in, sign_in_checking);
            let is_codex = backend == BackendKind::Codex;
            let show_device = is_codex && entry_sign_in == Some(CliSignIn::SignedOut);
            let show_check = matches!(entry_sign_in, Some(CliSignIn::Unknown) | None);
            div()
                .w_full()
                .pt(px(12.0))
                .pb(px(6.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0))
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(
                            if entry_sign_in == Some(CliSignIn::Expired) {
                                tokens.danger
                            } else {
                                tokens.text_secondary
                            },
                        ))
                        .child(msg),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            option_pill(
                                ("provider-signin-direct", idx),
                                primary_label,
                                true,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let sid = app.state.active_session_id.clone();
                                    app.state.provider_login.start_login(
                                        backend,
                                        ProviderLoginMethod::Browser,
                                        sid,
                                        None,
                                    );
                                    app.flush_provider_login_commands();
                                    cx.notify();
                                },
                            )),
                        )
                        .when(show_device, |row| {
                            row.child(
                                option_pill(
                                    ("provider-device-direct", idx),
                                    "Use a device code",
                                    false,
                                    tokens,
                                )
                                .on_click(cx.listener(
                                    move |app, _ev, _w, cx| {
                                        let sid = app.state.active_session_id.clone();
                                        app.state.provider_login.start_login(
                                            backend,
                                            ProviderLoginMethod::DeviceCode,
                                            sid,
                                            None,
                                        );
                                        app.flush_provider_login_commands();
                                        cx.notify();
                                    },
                                )),
                            )
                        })
                        .when(show_check, |row| {
                            row.child(
                                option_pill(
                                    ("provider-check-direct", idx),
                                    "Check again",
                                    false,
                                    tokens,
                                )
                                .on_click(cx.listener(
                                    |app, _ev, _w, cx| {
                                        app.send(ClientCommand::CheckProviderHealth);
                                        cx.notify();
                                    },
                                )),
                            )
                        }),
                )
        })
    } else {
        None
    };

    grouped_card(tokens)
        .p(px(16.0))
        .child(header)
        .when_some(branch, |card, el| card.child(el))
        .when_some(acp_detail, |card, el| card.child(el))
        .when_some(recovery_row, |card, el| card.child(el))
        .when_some(setup_panel, |card, panel| card.child(panel))
        .when_some(named_accounts, |card, el| card.child(el))
        .when(login_flow_visible, |card| {
            if let Some(backend) = login_backend {
                card.child(crate::views::provider_login::render_provider_login_panel(
                    app,
                    backend,
                    entry_sign_in,
                    false,
                    200 + idx,
                    tokens,
                    cx,
                ))
            } else {
                card
            }
        })
        .child(div().pt(px(8.0)).child(row_divider(tokens)))
        .child(footer)
}

/// The named accounts of a CLI, each with its own sign-in, and the form that adds one.
#[allow(clippy::too_many_arguments)]
fn render_named_accounts(
    card_idx: usize,
    backend: BackendKind,
    health: Option<&ProviderHealthEntry>,
    locked: bool,
    now_unix: i64,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let accounts = health.map_or(&[][..], |h| h.named_accounts.as_slice());
    // One sign-in runs per CLI.
    let busy = app
        .state
        .provider_login
        .slot(backend)
        .is_some_and(|slot| slot.is_active());
    let muted = ThemeTokens::color(tokens.text_secondary);
    let mut list = div().w_full().flex().flex_col();
    for (a_idx, account) in accounts.iter().enumerate() {
        let salt = card_idx * 100 + a_idx;
        let signed_in = matches!(account.sign_in, Some(CliSignIn::SignedIn { .. }));
        let mut status = if account.sign_in_checking {
            "Checking…".to_string()
        } else {
            account
                .sign_in
                .unwrap_or(CliSignIn::Unknown)
                .label()
                .to_string()
        };
        if let Some(until) = account.rate_limited_until.filter(|until| *until > now_unix) {
            status = format!(
                "{status} · Rate limited · {}",
                format_reset_time(until, now_unix)
            );
        }
        let dir = account.dir.clone();
        let name = account.name.clone();
        let primary = if signed_in {
            option_pill(("account-signout", salt), "Sign out", false, tokens).on_click(cx.listener(
                {
                    let dir = dir.clone();
                    move |app, _ev, window, cx| {
                        app.state
                            .provider_login
                            .request_sign_out_confirm(backend, Some(dir.clone()));
                        app.sign_out_cancel_focus.focus(window);
                        cx.notify();
                    }
                },
            ))
        } else {
            let label = if account.sign_in == Some(CliSignIn::Expired) {
                "Sign in again"
            } else {
                "Sign in"
            };
            option_pill(("account-signin", salt), label, true, tokens).on_click(cx.listener({
                let dir = dir.clone();
                move |app, _ev, _w, cx| {
                    let sid = app.state.active_session_id.clone();
                    app.state.provider_login.start_login(
                        backend,
                        ProviderLoginMethod::Browser,
                        sid,
                        Some(dir.clone()),
                    );
                    app.flush_provider_login_commands();
                    cx.notify();
                }
            }))
        };
        let device = (backend == BackendKind::Codex && !signed_in).then(|| {
            option_pill(("account-device", salt), "Use a device code", false, tokens)
                .when(busy, |el| el.opacity(0.5))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    let sid = app.state.active_session_id.clone();
                    app.state.provider_login.start_login(
                        backend,
                        ProviderLoginMethod::DeviceCode,
                        sid,
                        Some(dir.clone()),
                    );
                    app.flush_provider_login_commands();
                    cx.notify();
                }))
        });
        list = list.child(row_divider(tokens)).child(
            div()
                .w_full()
                .py(px(8.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(app.state.shown_name(&sanitize_single_line(&name))),
                        )
                        .child(if account.sign_in_checking {
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .min_w_0()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(muted)
                                .child(
                                    super::super::Loading::inline(
                                        "Checking…",
                                        tokens,
                                        app.state.appearance.reduced_motion,
                                    )
                                    .key(format!("provider-acct-check-{salt}"))
                                    .immediate_label(),
                                )
                                .child(div().truncate().child(format!(
                                    "· {}",
                                    app.state.shown_name(&sanitize_single_line(&account.dir))
                                )))
                                .into_any_element()
                        } else {
                            div()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(muted)
                                .child(format!(
                                    "{status} · {}",
                                    app.state.shown_name(&sanitize_single_line(&account.dir))
                                ))
                                .into_any_element()
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(primary.when(busy, |el| el.opacity(0.5)))
                        .when_some(device, |row, el| row.child(el))
                        .child(
                            danger_pill(("account-remove", salt), "Remove", tokens).on_click(
                                cx.listener(move |app, _ev, _w, cx| {
                                    app.state.request_confirmation(
                                        PendingConfirmation::RemoveAccount {
                                            backend,
                                            name: name.clone(),
                                        },
                                    );
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        );
    }

    let form = &app.state.settings.account_form;
    if form.backend != Some(backend) {
        return list;
    }
    let focus = app.state.settings.focus;
    let field = |id: &'static str, value: &str, placeholder: String, target: SettingsFocus| {
        let focused = focus == target;
        div()
            .id((id, card_idx))
            .cursor_text()
            .w_full()
            .h(px(32.0))
            .px_2p5()
            .rounded(px(radius::CONTROL))
            .border_1()
            .border_color(ThemeTokens::color(if focused {
                tokens.border_focus
            } else {
                tokens.border_hairline
            }))
            .bg(ThemeTokens::color(tokens.surface_input_subtle))
            .flex()
            .items_center()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(if value.is_empty() {
                tokens.text_muted
            } else {
                tokens.text_primary
            }))
            .when(focused && value.is_empty(), |row| {
                row.child(caret_bar(app.caret_visible, 13.0, tokens))
            })
            .child(div().min_w_0().truncate().child(if value.is_empty() {
                placeholder
            } else {
                sanitize_single_line(value)
            }))
            .when(focused && !value.is_empty(), |row| {
                row.child(caret_bar(app.caret_visible, 13.0, tokens))
            })
    };
    let suggested = Some(form.name.trim())
        .filter(|name| !name.is_empty())
        .and_then(|name| account_folder(backend, name, ""))
        .map_or_else(
            || "Folder (suggested from the name)".to_string(),
            |dir| app.state.shown_name(&dir.to_string_lossy()),
        );
    let name_field = field(
        "account-name",
        &form.name,
        "Name, for example Work".to_string(),
        SettingsFocus::AccountName,
    )
    .on_click(cx.listener(|app, _ev, _w, cx| {
        app.state.settings.focus = SettingsFocus::AccountName;
        cx.notify();
    }));
    let folder_field = field(
        "account-folder",
        &form.folder,
        suggested,
        SettingsFocus::AccountFolder,
    )
    .on_click(cx.listener(|app, _ev, _w, cx| {
        app.state.settings.focus = SettingsFocus::AccountFolder;
        cx.notify();
    }));
    list.child(row_divider(tokens)).child(
        div()
            .w_full()
            .py(px(8.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(muted)
                    .child(
                        "A new account has its own settings, instructions, plugins and history. A folder you already use keeps its sign-in.",
                    ),
            )
            .child(name_field)
            .child(folder_field)
            .when_some(
                app.state
                    .settings
                    .feedback_message
                    .as_ref()
                    .filter(|_| app.state.settings.feedback_is_error),
                |col, message| {
                    col.child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child(app.state.shown(message)),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(
                        option_pill(("account-add", card_idx), "Add account", true, tokens)
                            .when(locked, |el| el.opacity(0.5))
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.submit_account_form(cx);
                            })),
                    )
                    .child(
                        option_pill(("account-cancel", card_idx), "Cancel", false, tokens)
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.state.settings.cancel_account_form();
                                cx.notify();
                            })),
                    ),
            ),
    )
}

fn render_available_agents_list(
    rows: &[(usize, &ProviderRow)],
    health: &[ProviderHealthEntry],
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let mut list = grouped_card(tokens);
    for (pos, &(idx, row)) in rows.iter().enumerate() {
        if pos > 0 {
            list = list.child(row_divider(tokens));
        }
        let brand = provider_brand(&row.id);
        let title = sanitize_single_line(&cli_display_title(&row.id));
        let subtitle = match &row.id {
            ProviderId::Acp(agent) => {
                format!(
                    "Not installed · {}",
                    crate::models::acp_agent_protocol_detail(agent)
                )
            }
            _ => "Not installed".to_string(),
        };
        let entry = find_cli_health(health, &row.id);
        let setup = entry.and_then(|e| e.setup.as_ref());
        let docs_url = setup
            .map(|s| s.docs_url.clone())
            .filter(|url| !url.is_empty());
        let setup_panel = entry.and_then(|e| {
            crate::views::provider_login::render_cli_setup_panel(
                app,
                e,
                false,
                400 + idx,
                tokens,
                cx,
            )
        });

        let action = if setup_panel.is_some() {
            None
        } else if let Some(url) = docs_url {
            Some(
                option_pill(("available-docs", idx), "Install guide", false, tokens)
                    .on_click(cx.listener(move |_app, _ev, _w, cx| cx.open_url(&url)))
                    .into_any_element(),
            )
        } else {
            Some(
                option_pill(("available-setup", idx), "Run setup", false, tokens)
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.open_setup_from_settings();
                        cx.notify();
                    }))
                    .into_any_element(),
            )
        };

        list = list.child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(12.0))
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
                                                .text_color(ThemeTokens::color(tokens.text_muted))
                                                .child(subtitle),
                                        ),
                                ),
                        )
                        .when_some(action, |el, btn| el.child(btn)),
                )
                .when_some(setup_panel, |col, panel| col.child(panel)),
        );
    }
    list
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
    width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let locked = settings.saving_config || settings.config_problem.is_some();
    let health = &app.state.setup.provider_health;
    let narrow = width < NARROW_LAYOUT_WIDTH;
    let now_unix = now_unix_secs();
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
        .gap(px(12.0))
        .child(div().flex_1().min_w(px(220.0)).child(section_heading(
            "Providers",
            "Manage coding agents and their accounts.",
            tokens,
        )))
        .child(
            div()
                .pt_1()
                .px(px(16.0))
                .flex()
                .flex_wrap()
                .gap(px(8.0))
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

    let mut installed_cli: Vec<(usize, &ProviderRow)> = Vec::new();
    let mut available_cli: Vec<(usize, &ProviderRow)> = Vec::new();
    for (idx, row) in rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !matches!(r.id, ProviderId::Native(_)))
    {
        let entry = find_cli_health(health, &row.id);
        let unavailable =
            entry.is_some_and(|h| matches!(h.status, ProviderHealthStatus::Unavailable { .. }));
        if row.ready && !unavailable {
            installed_cli.push((idx, row));
        } else {
            available_cli.push((idx, row));
        }
    }
    installed_cli.sort_by_key(|(_, row)| cli_sort_key(&row.id));
    available_cli.sort_by_key(|(_, row)| cli_sort_key(&row.id));

    let mut installed_cards = div().flex().flex_col().gap(px(16.0));
    for (idx, row) in &installed_cli {
        let entry = find_cli_health(health, &row.id);
        installed_cards = installed_cards.child(render_installed_provider_card(
            *idx, row, entry, locked, narrow, now_unix, app, tokens, cx,
        ));
    }

    let api_providers = [
        LlmProviderKind::Anthropic,
        LlmProviderKind::OpenAi,
        LlmProviderKind::Gemini,
    ];

    let mut api_card = grouped_card(tokens);
    for (idx, provider) in api_providers.iter().copied().enumerate() {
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
        let source_text = match source {
            ApiKeySource::Keychain => "Keychain · Key stored (access not verified)",
            ApiKeySource::Environment => "Environment variable (overrides stored key)",
            ApiKeySource::None => "Not configured",
        };
        let model_info = provider_model_summary(
            &provider_id,
            &settings.parsed_config,
            &app.state.default_provider_models(),
        );
        let native_health = find_native_health(health, provider);
        let meta_line = match (model_info, native_health) {
            (Some(models), Some(h)) if h.last_checked_at > 0 => format!(
                "{models} · Checked {}",
                format_relative_age(h.last_checked_at, now_unix)
            ),
            (Some(models), _) => models,
            (None, _) => source_text.to_string(),
        };
        let show_source_separately = model_info_present(
            &provider_id,
            &settings.parsed_config,
            &app.state.default_provider_models(),
        );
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
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.0))
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(compact_key_tile(tokens))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_baseline()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .text_size(px(font_size::BASE))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ThemeTokens::color(
                                                            tokens.text_primary,
                                                        ))
                                                        .child(provider_label(provider)),
                                                )
                                                .when(show_source_separately, |row| {
                                                    row.child(
                                                        div()
                                                            .text_size(px(font_size::TRIGGER))
                                                            .text_color(ThemeTokens::color(
                                                                if source == ApiKeySource::None {
                                                                    tokens.text_muted
                                                                } else {
                                                                    tokens.text_secondary
                                                                },
                                                            ))
                                                            .child(source_text),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(font_size::TRIGGER))
                                                .text_color(ThemeTokens::color(
                                                    if source == ApiKeySource::None
                                                        && !show_source_separately
                                                    {
                                                        tokens.text_muted
                                                    } else {
                                                        tokens.text_secondary
                                                    },
                                                ))
                                                .child(sanitize_single_line(&meta_line)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    option_pill(
                                        ("set-key", idx),
                                        if source == ApiKeySource::None {
                                            "Add key"
                                        } else {
                                            "Update key"
                                        },
                                        entering.is_some(),
                                        tokens,
                                    )
                                    .on_click(cx.listener(
                                        move |app, _ev, _w, cx| {
                                            app.state.settings.begin_api_key_entry(provider);
                                            cx.notify();
                                        },
                                    )),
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
                                        .on_click(
                                            cx.listener(move |app, _ev, _w, cx| {
                                                app.state.request_confirmation(
                                                    PendingConfirmation::DeleteProviderApiKey {
                                                        provider,
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        ),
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
                                    .child(div().min_w_0().truncate().child(if count == 0 {
                                        "Type or paste API key (masked)…".to_string()
                                    } else {
                                        format!("{masked} ({count} chars)")
                                    }))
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

    let advanced_link = div().px(px(16.0)).pt(px(4.0)).flex().items_center().child(
        div()
            .id("providers-open-agent-settings")
            .tab_index(0)
            .focus(super::super::provider_login::focus_style(tokens))
            .cursor_pointer()
            .px_2()
            .py_1()
            .rounded(px(radius::CONTROL))
            .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child("Advanced agent & ACP settings")
            .child(lucide_icon(Icon::ChevronRight, 13.0, tokens.text_muted))
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.select_settings_section(SettingsSection::Agents, cx);
            })),
    );

    div()
        .flex()
        .flex_col()
        .gap(px(16.0))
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
        .when(!installed_cli.is_empty(), |col| col.child(installed_cards))
        .when(!available_cli.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(group_label("Available agents", tokens))
                    .child(
                        div()
                            .px(px(16.0))
                            .pb_1()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("Install one and it appears above, ready to sign in."),
                    )
                    .child(render_available_agents_list(
                        &available_cli,
                        health,
                        app,
                        tokens,
                        cx,
                    )),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(group_label("Direct API", tokens))
                .child(
                    div()
                        .px(px(16.0))
                        .pb_1()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(
                            "Uses your own API key stored in the OS keychain. Requests are billed directly by the provider. Storing a key does not verify access.",
                        ),
                )
                .child(api_card),
        )
        .child(advanced_link)
}

fn model_info_present(
    id: &ProviderId,
    config: &zeal_core::ZealConfig,
    provider_models: &[zeal_protocol::ProviderModels],
) -> bool {
    provider_model_summary(id, config, provider_models).is_some()
}
