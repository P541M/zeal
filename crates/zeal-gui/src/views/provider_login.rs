//! Reusable GPUI component for guided Codex and Claude Code sign-in / sign-out,
//! shared by Onboarding and Settings -> Agents.

use crate::provider_login::{
    is_active_phase, phase_summary_text, provider_display_name, sign_out_confirmation_text,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::ZealGuiApp;
use gpui::{
    ClipboardItem, Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px,
};
use zeal_protocol::{
    BackendKind, CliAuthMethod, CliSignIn, ClientCommand, ProviderLoginAction, ProviderLoginMethod,
    ProviderLoginPhase,
};

/// Marks the button that Tab has reached.
pub(super) fn focus_style(
    tokens: &ThemeTokens,
) -> impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement + 'static {
    let border = ThemeTokens::color(tokens.border_focus);
    let background = ThemeTokens::color(tokens.bg_pill);
    move |style| style.border_1().border_color(border).bg(background)
}

fn action_button(
    id: (&'static str, usize),
    label: &'static str,
    primary: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(focus_style(tokens))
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
        .child(label)
}

/// Renders the guided sign-in / sign-out control panel for `backend` (`Claude` or `Codex`).
pub(crate) fn render_provider_login_panel(
    app: &ZealGuiApp,
    backend: BackendKind,
    sign_in: Option<CliSignIn>,
    id_salt: usize,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let Some(slot) = app.state.provider_login.slot(backend) else {
        return div().into_any_element();
    };
    let mono_family = app.state.appearance.mono_font_family();
    let is_codex = backend == BackendKind::Codex;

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
                    .child(sign_out_confirmation_text(backend)),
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
    let status = slot.status.as_ref().filter(|s| {
        !(s.phase == ProviderLoginPhase::Succeeded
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
                .child(summary),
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
            ProviderLoginPhase::Cancelled => {
                if !is_sign_out {
                    let retry_method = status.method;
                    has_actions = true;
                    actions = actions.child(
                        action_button(("pl-retry-cancel", id_salt), "Try again", true, tokens)
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let sid = app.state.active_session_id.clone();
                                app.state
                                    .provider_login
                                    .start_login(backend, retry_method, sid);
                                app.flush_provider_login_commands();
                                cx.notify();
                            })),
                    );
                }
            }
            ProviderLoginPhase::Failed { .. } => {
                let retry_method = status.method;
                let fallback = status.terminal_command.clone();
                if !fallback.is_empty() {
                    let copy_cmd = fallback.clone();
                    container = container.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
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
                if !is_sign_out {
                    has_actions = true;
                    actions = actions.child(
                        action_button(("pl-retry-failed", id_salt), "Try again", true, tokens)
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let sid = app.state.active_session_id.clone();
                                app.state
                                    .provider_login
                                    .start_login(backend, retry_method, sid);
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

        // While active, do not show idle sign-in/sign-out buttons below.
        if is_active_phase(phase) {
            return container.into_any_element();
        }
    }

    // 3) Idle actions based on current sign-in status.
    let mut idle_actions = div().flex().flex_wrap().items_center().gap_2();
    match sign_in {
        Some(CliSignIn::SignedIn { .. }) => {
            if is_codex {
                container = container.child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Your current account stays signed in until you finish."),
                );
            }
            idle_actions = idle_actions
                .child(
                    action_button(("pl-reconnect", id_salt), "Reconnect", false, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            let sid = app.state.active_session_id.clone();
                            app.state.provider_login.start_login(
                                backend,
                                ProviderLoginMethod::Browser,
                                sid,
                            );
                            app.flush_provider_login_commands();
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    action_button(("pl-signout", id_salt), "Sign out", false, tokens).on_click(
                        cx.listener(move |app, _ev, window, cx| {
                            app.state.provider_login.request_sign_out_confirm(backend);
                            app.sign_out_cancel_focus.focus(window);
                            cx.notify();
                        }),
                    ),
                );
        }
        Some(CliSignIn::Expired) => {
            idle_actions = idle_actions.child(
                action_button(("pl-signin-again", id_salt), "Sign in again", true, tokens)
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        let sid = app.state.active_session_id.clone();
                        app.state.provider_login.start_login(
                            backend,
                            ProviderLoginMethod::Browser,
                            sid,
                        );
                        app.flush_provider_login_commands();
                        cx.notify();
                    })),
            );
        }
        Some(CliSignIn::SignedOut) => {
            idle_actions = idle_actions.child(
                action_button(("pl-signin-out", id_salt), "Sign in", true, tokens).on_click(
                    cx.listener(move |app, _ev, _w, cx| {
                        let sid = app.state.active_session_id.clone();
                        app.state.provider_login.start_login(
                            backend,
                            ProviderLoginMethod::Browser,
                            sid,
                        );
                        app.flush_provider_login_commands();
                        cx.notify();
                    }),
                ),
            );
            if is_codex {
                idle_actions = idle_actions.child(
                    action_button(
                        ("pl-signin-device", id_salt),
                        "Use a device code",
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        let sid = app.state.active_session_id.clone();
                        app.state.provider_login.start_login(
                            backend,
                            ProviderLoginMethod::DeviceCode,
                            sid,
                        );
                        app.flush_provider_login_commands();
                        cx.notify();
                    })),
                );
            }
        }
        Some(CliSignIn::Unknown) | None => {
            let name = provider_display_name(backend);
            container = container.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!(
                        "Sign in with {name} in your browser, or check status again."
                    )),
            );
            idle_actions = idle_actions
                .child(
                    action_button(("pl-signin-unk", id_salt), "Sign in", true, tokens).on_click(
                        cx.listener(move |app, _ev, _w, cx| {
                            let sid = app.state.active_session_id.clone();
                            app.state.provider_login.start_login(
                                backend,
                                ProviderLoginMethod::Browser,
                                sid,
                            );
                            app.flush_provider_login_commands();
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    action_button(("pl-check-unk", id_salt), "Check again", false, tokens)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        })),
                );
        }
    }

    container.child(idle_actions).into_any_element()
}
