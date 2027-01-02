//! Reusable GPUI component for guided Codex and Claude Code sign-in / sign-out,
//! shared by Onboarding and Settings -> Agents.

use crate::actions::sanitize_single_line;
use crate::provider_login::{
    PanelAction, is_active_phase, phase_summary_text, provider_display_name, settled_panel_actions,
    sign_out_confirmation_text,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{
    ClipboardItem, Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px,
};
use zeal_protocol::{
    BackendKind, CliAuthMethod, CliInstallState, CliSignIn, ClientCommand, ProviderHealthEntry,
    ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase,
};

/// Marks the button that Tab has reached.
pub(super) fn focus_style(
    tokens: &ThemeTokens,
) -> impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement + 'static {
    let border = ThemeTokens::color(tokens.accent);
    let background = ThemeTokens::color(tokens.bg_pill);
    move |style| style.border_1().border_color(border).bg(background)
}

fn primary_focus_style(
    tokens: &ThemeTokens,
) -> impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement + 'static {
    let border = ThemeTokens::color(tokens.accent_text);
    let background = ThemeTokens::color(tokens.accent_soft);
    move |style| style.border_1().border_color(border).bg(background)
}

fn action_button(
    id: (&'static str, usize),
    label: &'static str,
    primary: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let btn = div()
        .id(id)
        .tab_index(0)
        .flex_shrink_0()
        .whitespace_nowrap()
        .cursor_pointer()
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(if primary {
            tokens.accent
        } else {
            tokens.border_subtle
        }))
        .bg(ThemeTokens::color(if primary {
            tokens.accent_soft
        } else {
            tokens.surface_subtle
        }))
        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
        .text_size(px(font_size::TRIGGER))
        .font_weight(if primary {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(ThemeTokens::color(if primary {
            tokens.accent_text
        } else {
            tokens.text_primary
        }))
        .child(label);
    if primary {
        btn.focus(primary_focus_style(tokens))
    } else {
        btn.focus(focus_style(tokens))
    }
}

/// Renders the guided sign-in / sign-out control panel for `backend` (`Claude` or `Codex`).
pub(crate) fn render_provider_login_panel(
    app: &ZealGuiApp,
    backend: BackendKind,
    sign_in: Option<CliSignIn>,
    // Onboarding has no rows for named accounts, unlike Settings.
    default_only: bool,
    id_salt: usize,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let Some(slot) = app.state.provider_login.slot(backend) else {
        return div().into_any_element();
    };
    // The install panel shows a running install or update.
    if slot.is_active() && slot.setup_status().is_some() {
        return div().into_any_element();
    }
    let mono_family = app.state.appearance.mono_font_family();
    let is_codex = backend == BackendKind::Codex;
    // A flow of a named account says whose it is. `sign_in` is the default account's.
    let flow = if default_only {
        slot.default_panel_status()
    } else {
        slot.status.as_ref()
    };
    let status_account = flow.and_then(|s| s.account.clone());
    let account_name = |dir: &str| {
        let accounts = &app.state.settings.parsed_config.accounts;
        app.state
            .shown_name(accounts.name_for_dir(backend, dir).unwrap_or(dir))
    };
    let sign_in = sign_in.filter(|_| status_account.is_none());

    // 1) Inline sign-out confirmation (Cancel emphasized by default).
    if slot.confirm_sign_out {
        return div()
            .mt_2()
            .p_3()
            .rounded(px(radius::ROW))
            .border_1()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .bg(ThemeTokens::color(tokens.surface_subtle))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(sign_out_confirmation_text(
                        backend,
                        slot.confirm_account.as_deref().map(account_name).as_deref(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        action_button(("pl-signout-cancel", id_salt), "Cancel", true, tokens)
                            .track_focus(&app.sign_out_cancel_focus)
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.state.provider_login.cancel_sign_out_confirm(backend);
                                cx.notify();
                            })),
                    )
                    .child(
                        action_button(("pl-signout-confirm", id_salt), "Sign out", false, tokens)
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let sid = app.state.active_session_id.clone();
                                app.state.provider_login.confirm_sign_out(backend, sid);
                                app.flush_provider_login_commands();
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element();
    }

    let mut container = div()
        .mt_2()
        .p_3()
        .rounded(px(radius::ROW))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .flex_col()
        .gap_2();

    // 2) Active or recently completed login status.
    // A success message that the current sign-in state contradicts is stale.
    let status = flow.filter(|s| {
        !s.action.is_setup()
            && !(s.phase == ProviderLoginPhase::Succeeded
                && s.action == ProviderLoginAction::SignIn
                && matches!(sign_in, Some(CliSignIn::SignedOut | CliSignIn::Expired)))
    });
    if let Some(status) = status {
        let phase = status.phase;
        let is_sign_out = status.action == ProviderLoginAction::SignOut;
        let summary = app.state.shown(phase_summary_text(status));

        container = container.child(
            div()
                .text_size(px(font_size::TRIGGER))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(match phase {
                    ProviderLoginPhase::Succeeded => tokens.status_ready_text,
                    ProviderLoginPhase::Failed { .. } => tokens.danger,
                    ProviderLoginPhase::Unconfirmed => tokens.warning,
                    _ => tokens.text_primary,
                }))
                .child(match status_account.as_deref() {
                    Some(dir) => format!("{}: {summary}", account_name(dir)),
                    None => summary,
                }),
        );

        if matches!(phase, ProviderLoginPhase::Succeeded)
            && !is_sign_out
            && matches!(
                sign_in,
                Some(CliSignIn::SignedIn {
                    method: CliAuthMethod::ApiKey
                })
            )
        {
            container = container.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Requests use an API key, which may be billed separately."),
            );
        }

        if matches!(phase, ProviderLoginPhase::WaitingForDeviceCode) {
            if let Some(host) = &slot.host {
                container = container.child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!("Host: {host}")),
                );
            }
            if let Some(code) = &slot.user_code {
                container = container.child(
                    div()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(tokens.bg_surface))
                        .font_family(mono_family)
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(code.expose().to_string()),
                );
            }
        } else if matches!(phase, ProviderLoginPhase::WaitingForBrowser { .. })
            && let Some(host) = &slot.host
        {
            container = container.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!("Host: {host}")),
            );
        }

        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        let mut has_actions = false;

        match phase {
            ProviderLoginPhase::Starting => {
                if !is_sign_out {
                    has_actions = true;
                    actions = actions.child(
                        action_button(("pl-cancel-start", id_salt), "Cancel", false, tokens)
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                app.state.provider_login.request_cancel(backend);
                                app.flush_provider_login_commands();
                                cx.notify();
                            })),
                    );
                }
            }
            ProviderLoginPhase::WaitingForBrowser { prompt_ready } => {
                has_actions = true;
                if is_codex && prompt_ready && slot.started_here {
                    actions = actions
                        .child(
                            action_button(("pl-open-again", id_salt), "Open again", true, tokens)
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.provider_login.request_open_again(backend);
                                    app.flush_provider_login_commands();
                                    cx.notify();
                                })),
                        )
                        .child(
                            action_button(("pl-copy-link", id_salt), "Copy link", false, tokens)
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.provider_login.request_copy_link(backend);
                                    app.flush_provider_login_commands();
                                    cx.notify();
                                })),
                        );
                }
                actions = actions.child(
                    action_button(("pl-cancel-browser", id_salt), "Cancel", false, tokens)
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.state.provider_login.request_cancel(backend);
                            app.flush_provider_login_commands();
                            cx.notify();
                        })),
                );
            }
            ProviderLoginPhase::WaitingForDeviceCode => {
                has_actions = true;
                if slot.started_here {
                    actions = actions
                        .child(
                            action_button(("pl-open-device", id_salt), "Open page", true, tokens)
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.provider_login.request_open_again(backend);
                                    app.flush_provider_login_commands();
                                    cx.notify();
                                })),
                        )
                        .child(
                            action_button(("pl-copy-code", id_salt), "Copy code", false, tokens)
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.state.provider_login.request_copy_code(backend);
                                    app.flush_provider_login_effects(cx);
                                    cx.notify();
                                })),
                        );
                }
                actions = actions.child(
                    action_button(("pl-cancel-device", id_salt), "Cancel", false, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            app.state.provider_login.request_cancel(backend);
                            app.flush_provider_login_commands();
                            cx.notify();
                        }),
                    ),
                );
            }
            ProviderLoginPhase::Checking | ProviderLoginPhase::Succeeded => {}
            ProviderLoginPhase::Unconfirmed => {
                if status_account.is_some() {
                    has_actions = true;
                    actions = actions.child(
                        action_button(
                            ("pl-unconfirmed-check", id_salt),
                            "Check again",
                            true,
                            tokens,
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        })),
                    );
                }
            }
            ProviderLoginPhase::Cancelled => {
                if !is_sign_out && status_account.is_some() {
                    let retry_method = status.method;
                    let retry_account = status.account.clone();
                    has_actions = true;
                    actions = actions.child(
                        action_button(("pl-retry-cancel", id_salt), "Try again", true, tokens)
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let sid = app.state.active_session_id.clone();
                                app.state.provider_login.start_login(
                                    backend,
                                    retry_method,
                                    sid,
                                    retry_account.clone(),
                                );
                                app.flush_provider_login_commands();
                                cx.notify();
                            })),
                    );
                }
            }
            ProviderLoginPhase::Failed { .. } => {
                let retry_method = status.method;
                let retry_account = status.account.clone();
                let fallback = status.terminal_command.clone();
                if !fallback.is_empty() {
                    let copy_cmd = fallback.clone();
                    container = container.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.bg_surface))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_x_hidden()
                                            .truncate()
                                            .font_family(mono_family)
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(fallback),
                                    )
                                    .child(
                                        action_button(
                                            ("pl-copy-fallback", id_salt),
                                            "Copy",
                                            false,
                                            tokens,
                                        )
                                        .on_click(
                                            cx.listener(move |_app, _ev, _w, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_cmd.clone(),
                                                ));
                                            }),
                                        ),
                                    ),
                            )
                            .when(is_codex && !is_sign_out, |col| {
                                col.child(
                                    div()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(
                                            "This signs out the current account before it starts.",
                                        ),
                                )
                            }),
                    );
                }
                if !is_sign_out && status_account.is_some() {
                    has_actions = true;
                    actions = actions.child(
                        action_button(("pl-retry-failed", id_salt), "Try again", true, tokens)
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let sid = app.state.active_session_id.clone();
                                app.state.provider_login.start_login(
                                    backend,
                                    retry_method,
                                    sid,
                                    retry_account.clone(),
                                );
                                app.flush_provider_login_commands();
                                cx.notify();
                            })),
                    );
                }
            }
        }

        if has_actions {
            container = container.child(actions);
        }

        // While active, do not show idle sign-in/sign-out buttons below. A named
        // account has its own buttons on its row in Settings.
        if is_active_phase(phase) || status_account.is_some() {
            return container.into_any_element();
        }
    }

    // 3) Settled / idle actions (deduplicated against finished sign-in phases).
    let finished_sign_in_outcome = status.is_some_and(|s| {
        s.action == ProviderLoginAction::SignIn
            && matches!(
                s.phase,
                ProviderLoginPhase::Unconfirmed
                    | ProviderLoginPhase::Cancelled
                    | ProviderLoginPhase::Failed { .. }
            )
    });
    if !finished_sign_in_outcome {
        if is_codex && matches!(sign_in, Some(CliSignIn::SignedIn { .. })) {
            container = container.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Your current account stays signed in until you finish."),
            );
        } else if matches!(sign_in, Some(CliSignIn::Unknown) | None) {
            let name = provider_display_name(backend);
            container = container.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!(
                        "Sign in with {name} in your browser, or check status again."
                    )),
            );
        }
    }

    let mut idle_actions = div().flex().flex_wrap().items_center().gap_2();
    for (action, primary) in settled_panel_actions(backend, sign_in, status) {
        let btn =
            match action {
                PanelAction::TryAgain(retry_method) => {
                    action_button(("pl-retry", id_salt), action.label(), primary, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            let sid = app.state.active_session_id.clone();
                            app.state
                                .provider_login
                                .start_login(backend, retry_method, sid, None);
                            app.flush_provider_login_commands();
                            cx.notify();
                        }),
                    )
                }
                PanelAction::SignIn { again } => {
                    let id = if again {
                        "pl-signin-again"
                    } else {
                        "pl-signin-out"
                    };
                    action_button((id, id_salt), action.label(), primary, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            let sid = app.state.active_session_id.clone();
                            app.state.provider_login.start_login(
                                backend,
                                ProviderLoginMethod::Browser,
                                sid,
                                None,
                            );
                            app.flush_provider_login_commands();
                            cx.notify();
                        }),
                    )
                }
                PanelAction::UseDeviceCode => action_button(
                    ("pl-signin-device", id_salt),
                    action.label(),
                    primary,
                    tokens,
                )
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    let sid = app.state.active_session_id.clone();
                    app.state.provider_login.start_login(
                        backend,
                        ProviderLoginMethod::DeviceCode,
                        sid,
                        None,
                    );
                    app.flush_provider_login_commands();
                    cx.notify();
                })),
                PanelAction::CheckAgain => {
                    action_button(("pl-check-unk", id_salt), action.label(), primary, tokens)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        }))
                }
                PanelAction::Reconnect => {
                    action_button(("pl-reconnect", id_salt), action.label(), primary, tokens)
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            let sid = app.state.active_session_id.clone();
                            app.state.provider_login.start_login(
                                backend,
                                ProviderLoginMethod::Browser,
                                sid,
                                None,
                            );
                            app.flush_provider_login_commands();
                            cx.notify();
                        }))
                }
                PanelAction::SignOut => {
                    action_button(("pl-signout", id_salt), action.label(), primary, tokens)
                        .on_click(cx.listener(move |app, _ev, window, cx| {
                            app.state
                                .provider_login
                                .request_sign_out_confirm(backend, None);
                            app.sign_out_cancel_focus.focus(window);
                            cx.notify();
                        }))
                }
            };
        idle_actions = idle_actions.child(btn);
    }

    container.child(idle_actions).into_any_element()
}

/// A button of the install panel. While `enabled` is false it is muted and
/// Tab skips it.
fn setup_button(
    id: (&'static str, usize),
    label: &'static str,
    primary: bool,
    enabled: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    if enabled {
        return action_button(id, label, primary, tokens);
    }
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .text_size(px(font_size::TRIGGER))
        .text_color(ThemeTokens::color(tokens.text_muted))
        .child(label)
}

/// The install state of a Claude Code or Codex entry and the action Zeal
/// proposes, shared by onboarding and Settings -> Providers. `None` while there
/// is nothing to act on or report.
pub(crate) fn render_cli_setup_panel(
    app: &ZealGuiApp,
    entry: &ProviderHealthEntry,
    show_path: bool,
    id_salt: usize,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<gpui::AnyElement> {
    let backend = entry.backend;
    let setup = entry.setup.as_ref()?;
    let slot = app.state.provider_login.slot(backend)?;
    let status = slot.setup_status();
    if !setup.state.needs_action() && status.is_none() {
        return None;
    }
    let busy = slot.is_active() || entry.sign_in_checking;
    let line = |text: String, color: u32| {
        div()
            .text_size(px(font_size::TRIGGER))
            .text_color(ThemeTokens::color(color))
            .child(text)
    };

    let mut versions = Vec::new();
    if let Some(version) = &entry.cli_version {
        versions.push(format!("Installed {}", sanitize_single_line(version)));
    }
    if let Some(latest) = &setup.latest_version {
        versions.push(format!("Latest {}", sanitize_single_line(latest)));
    }
    let mut panel = div()
        .mt_2()
        .p_3()
        .rounded(px(radius::ROW))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            line(
                format!(
                    "{}: {}",
                    provider_display_name(backend),
                    setup.state.label()
                ),
                if setup.state.needs_action() {
                    tokens.warning
                } else {
                    tokens.text_primary
                },
            )
            .font_weight(FontWeight::MEDIUM),
        );
    if !versions.is_empty() {
        panel = panel.child(line(versions.join(" · "), tokens.text_secondary));
    }
    if show_path
        && setup.state != CliInstallState::Missing
        && let Some(path) = &entry.detail
    {
        panel = panel.child(line(
            app.state.shown(&sanitize_single_line(path)),
            tokens.text_secondary,
        ));
    }
    if setup.check_failed {
        panel = panel.child(line(
            "The last update check failed.".to_string(),
            tokens.warning,
        ));
    }
    if let Some(status) = status {
        let color = match status.phase {
            ProviderLoginPhase::Succeeded => tokens.status_ready_text,
            ProviderLoginPhase::Failed { .. } => tokens.danger,
            ProviderLoginPhase::Unconfirmed => tokens.warning,
            _ => tokens.text_primary,
        };
        panel = panel.child(line(phase_summary_text(status).to_string(), color));
    }
    if !setup.state.needs_action() {
        return Some(panel.into_any_element());
    }
    match &setup.command {
        Some(command) => {
            panel = panel.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_x_hidden()
                    .truncate()
                    .px_2p5()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.bg_surface))
                    .font_family(app.state.appearance.mono_font_family())
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(app.state.shown(command)),
            );
        }
        None => {
            // Only a custom `[codex] binary` is missing without a proposal.
            let hint = if setup.state == CliInstallState::Missing {
                "The program set as [codex] binary was not found. Correct or clear that setting."
            } else {
                "Update it with the tool that installed it."
            };
            panel = panel.child(line(hint.to_string(), tokens.text_secondary));
        }
    }
    if setup.runnable {
        panel = panel.child(line(
            "Runs with your user permissions, outside Zeal's sandbox.".to_string(),
            tokens.text_secondary,
        ));
    }

    let mut actions = div().flex().flex_wrap().items_center().gap_2();
    if let Some(command) = &setup.command {
        if setup.runnable {
            let label = if setup.state == CliInstallState::Missing {
                "Install"
            } else {
                "Update"
            };
            let proposed = command.clone();
            let mut button = setup_button(("cli-setup-run", id_salt), label, true, !busy, tokens);
            if !busy {
                button = button.on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state
                        .provider_login
                        .start_setup(backend, proposed.clone());
                    app.flush_provider_login_commands();
                    cx.notify();
                }));
            }
            actions = actions.child(button);
        }
        let copy = command.clone();
        actions = actions.child(
            action_button(("cli-setup-copy", id_salt), "Copy command", false, tokens).on_click(
                cx.listener(move |_app, _ev, _w, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                }),
            ),
        );
    }
    let docs = setup.docs_url.clone();
    actions = actions.child(
        action_button(
            ("cli-setup-docs", id_salt),
            "Open instructions",
            false,
            tokens,
        )
        .on_click(cx.listener(move |_app, _ev, _w, cx| cx.open_url(&docs))),
    );
    Some(panel.child(actions).into_any_element())
}
