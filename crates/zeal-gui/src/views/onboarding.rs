//! Single-dialog desktop first-run onboarding flow (issue #22).
//!
//! Renders inside the main desktop window with a 480 px max-width modal,
//! 16 px corners and gutters, scrollable body, fixed Back / Skip / Continue
//! footer, and secret-free provider health evidence.

use crate::actions::sanitize_single_line;
use crate::icons::{Icon, brand_mark, lucide_icon};
use crate::models::{ProviderBrand, curated_catalog};
use crate::state::{
    GuiState, NewProjectField, NewProjectMode, SetupAgentMode, SetupFocus, SetupStep,
    setup_provider_status_label,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, palette_modal};
use gpui::{
    BoxShadow, Context, FontWeight, IntoElement, ParentElement, Styled, div, point, prelude::*, px,
    rgba,
};
use zeal_protocol::{
    ApiKeySource, BackendKind, ClientCommand, LlmProviderKind, ProviderHealthStatus, SetupStatus,
};

const DIALOG_MAX_WIDTH: f32 = 480.0;
const DIALOG_GUTTER: f32 = 16.0;

fn provider_display_name(provider: LlmProviderKind) -> &'static str {
    match provider {
        LlmProviderKind::Anthropic => "Anthropic",
        LlmProviderKind::OpenAi => "OpenAI",
        LlmProviderKind::Gemini => "Gemini",
    }
}

fn provider_brand(provider: LlmProviderKind) -> ProviderBrand {
    match provider {
        LlmProviderKind::Anthropic => ProviderBrand::Anthropic,
        LlmProviderKind::OpenAi => ProviderBrand::OpenAi,
        LlmProviderKind::Gemini => ProviderBrand::Gemini,
    }
}

fn cli_display_name(backend: BackendKind, acp_agent: Option<&str>) -> String {
    match backend {
        BackendKind::Claude => "Claude Code".to_string(),
        BackendKind::Codex => "Codex CLI".to_string(),
        BackendKind::Acp => acp_agent.unwrap_or("ACP agent").to_string(),
        BackendKind::Native => "API key".to_string(),
        BackendKind::Echo => "Echo".to_string(),
    }
}

fn cli_install_hint(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Claude => {
            "Install Claude Code CLI and run `claude` once to sign in, then click Check again."
        }
        BackendKind::Codex => {
            "Install Codex CLI and run `codex` once to sign in, then click Check again."
        }
        BackendKind::Acp => {
            "Install the configured ACP executable or update its path in config.toml, then click Check again."
        }
        BackendKind::Native | BackendKind::Echo => "",
    }
}

fn selected_summary(state: &GuiState) -> String {
    match state.setup.agent_mode {
        SetupAgentMode::Cli => {
            let name = cli_display_name(
                state.setup.selected_backend,
                state.setup.selected_acp_agent.as_deref(),
            );
            let model = state
                .setup
                .selected_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Agent default");
            format!("{name} · {model}")
        }
        SetupAgentMode::ApiKey => {
            let name = provider_display_name(state.setup.selected_provider);
            let model = state
                .setup
                .selected_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(match state.setup.selected_provider {
                    LlmProviderKind::Anthropic => "claude-sonnet-4-6",
                    LlmProviderKind::OpenAi => "gpt-4o",
                    LlmProviderKind::Gemini => "gemini-2.5-pro",
                });
            format!("{name} · {model}")
        }
    }
}

/// Renders the onboarding welcome screen, resolving canvas, or single setup dialog.
pub(crate) fn render_onboarding(
    app: &mut ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let progress = app.onboarding_progress().clamp(0.0, 1.0);
    let resolving = app.state.setup.resolving;
    let step = app.state.setup.step;

    let content = if resolving {
        render_resolving(tokens, cx).into_any_element()
    } else if step == SetupStep::Welcome {
        render_welcome(tokens, cx).into_any_element()
    } else {
        render_dialog(app, tokens, progress, cx).into_any_element()
    };

    div()
        .id("onboarding-backdrop")
        .occlude()
        .size_full()
        .bg(ThemeTokens::color(tokens.surface_canvas))
        .p(px(DIALOG_GUTTER))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(content)
}

fn render_resolving(tokens: &ThemeTokens, cx: &mut Context<ZealGuiApp>) -> impl IntoElement {
    div()
        .id("onboarding-resolving")
        .w_full()
        .max_w(px(DIALOG_MAX_WIDTH))
        .flex()
        .flex_col()
        .items_center()
        .gap_4()
        .child(brand_mark(48.0, tokens.text_primary))
        .child(
            div()
                .text_size(px(28.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Zeal"),
        )
        .child(
            div()
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("Checking local setup…"),
        )
        .child(
            div()
                .id("onboarding-resolving-skip")
                .cursor_pointer()
                .px_3p5()
                .py_1p5()
                .rounded(px(radius::CONTROL))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                .text_size(px(font_size::BUTTON))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Set up later")
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.skip_onboarding(cx);
                })),
        )
}

fn render_welcome(tokens: &ThemeTokens, cx: &mut Context<ZealGuiApp>) -> impl IntoElement {
    div()
        .id("onboarding-welcome")
        .w_full()
        .max_w(px(DIALOG_MAX_WIDTH))
        .flex()
        .flex_col()
        .items_center()
        .gap_6()
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(brand_mark(64.0, tokens.text_primary))
                .child(
                    div()
                        .text_size(px(32.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Zeal"),
                )
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Work on your code with the AI agent you choose."),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .id("onboarding-get-started")
                        .cursor_pointer()
                        .px_4()
                        .py_2()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.accent))
                        .bg(ThemeTokens::color(tokens.accent))
                        .hover(|s| s.opacity(0.92))
                        .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                        .text_size(px(font_size::BUTTON))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.surface_canvas))
                        .child("Get started")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.set_setup_step(SetupStep::Agent);
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("onboarding-set-up-later")
                        .cursor_pointer()
                        .px_4()
                        .py_2()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_subtle))
                        .bg(ThemeTokens::color(tokens.surface_subtle))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                        .text_size(px(font_size::BUTTON))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Set up later")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.skip_onboarding(cx);
                        })),
                ),
        )
}

fn render_dialog(
    app: &mut ZealGuiApp,
    tokens: &ThemeTokens,
    progress: f32,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let step = app.state.setup.step;
    let is_pending = step == SetupStep::Pending;
    let continue_enabled = app.state.setup_continue_enabled();
    let title = match step {
        SetupStep::Agent => "Connect an agent",
        SetupStep::Project => "Open a project",
        SetupStep::Pending => "Opening workspace",
        SetupStep::Welcome | SetupStep::Done => "Zeal",
    };
    let primary_label = match step {
        SetupStep::Agent => "Continue",
        SetupStep::Project => {
            if app.state.new_project_modal.mode == NewProjectMode::CreateNew {
                "Create project"
            } else {
                "Open project"
            }
        }
        SetupStep::Pending => "Opening…",
        SetupStep::Welcome => "Get started",
        SetupStep::Done => "Done",
    };
    let status_error = app.state.setup.status_save_error.clone();
    let summary_text = (step == SetupStep::Agent).then(|| selected_summary(&app.state));
    let wordmark_offset = (1.0 - progress) * 18.0;

    div()
        .w_full()
        .max_w(px(DIALOG_MAX_WIDTH))
        .max_h_full()
        .flex()
        .flex_col()
        .items_center()
        .gap_4()
        .child(
            div()
                .mt(px(wordmark_offset))
                .text_size(px(20.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Zeal"),
        )
        .child(
            div()
                .id("onboarding-dialog")
                .w_full()
                .max_w(px(DIALOG_MAX_WIDTH))
                .max_h_full()
                .min_h_0()
                .opacity(progress)
                .mt(px((1.0 - progress) * 10.0))
                .rounded(px(radius::MODAL))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.popover_bg()))
                .shadow(vec![BoxShadow {
                    color: rgba(0x0000_0040).into(),
                    offset: point(px(0.0), px(12.0)),
                    blur_radius: px(32.0),
                    spread_radius: px(0.0),
                }])
                .flex()
                .flex_col()
                .overflow_hidden()
                // Dialog header
                .child(
                    div()
                        .px_4()
                        .pt_4()
                        .pb_3()
                        .border_b_1()
                        .border_color(ThemeTokens::color(tokens.border_hairline))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(font_size::PAGE_TITLE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(title),
                        )
                        .child(
                            div()
                                .id("onboarding-header-skip")
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .rounded(px(radius::CONTROL))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .focus(|s| {
                                    s.border_1()
                                        .border_color(ThemeTokens::color(tokens.border_focus))
                                })
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if app.state.setup.manual_reopen {
                                    "Close"
                                } else {
                                    "Set up later"
                                })
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.skip_onboarding(cx);
                                })),
                        ),
                )
                // Scrollable body
                .child(
                    div()
                        .id("onboarding-dialog-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px_4()
                        .py_4()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(match step {
                            SetupStep::Agent => {
                                render_agent_step(app, tokens, cx).into_any_element()
                            }
                            SetupStep::Project => {
                                render_project_step(app, tokens, cx).into_any_element()
                            }
                            SetupStep::Pending => {
                                render_pending_step(app, tokens).into_any_element()
                            }
                            SetupStep::Welcome | SetupStep::Done => div().into_any_element(),
                        })
                        .when_some(status_error, |body, err| {
                            body.child(
                                div()
                                    .p_3()
                                    .rounded(px(radius::CONTROL))
                                    .border_1()
                                    .border_color(ThemeTokens::color(tokens.danger))
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens.danger))
                                            .child(format!(
                                                "Could not save setup preference: {}",
                                                sanitize_single_line(&err)
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("onboarding-retry-status-save")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .px_2p5()
                                            .py_1()
                                            .rounded(px(radius::CONTROL))
                                            .bg(ThemeTokens::color(tokens.bg_pill))
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child("Retry")
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                let target = if app.state.setup.session_confirmed {
                                                    SetupStatus::Complete
                                                } else {
                                                    SetupStatus::Dismissed
                                                };
                                                if let Some(cmd) = app
                                                    .state
                                                    .build_save_setup_status_command(target)
                                                {
                                                    app.send(cmd);
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            )
                        }),
                )
                // Fixed footer
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(ThemeTokens::color(tokens.border_hairline))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when_some(summary_text, |footer, summary| {
                            footer.child(
                                div()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .truncate()
                                    .child(format!("Selected: {}", sanitize_single_line(&summary))),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .id("onboarding-back-btn")
                                        .when(!is_pending, |el| el.cursor_pointer())
                                        .when(is_pending, |el| el.opacity(0.45))
                                        .px_3()
                                        .py_1p5()
                                        .rounded(px(radius::CONTROL))
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.border_subtle))
                                        .bg(ThemeTokens::color(tokens.surface_subtle))
                                        .when(!is_pending, |el| {
                                            el.hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                                    app.onboarding_back(cx);
                                                }))
                                        })
                                        .focus(|s| {
                                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                        })
                                        .text_size(px(font_size::BUTTON))
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child("Back"),
                                )
                                .child(
                                    div()
                                        .id("onboarding-continue-btn")
                                        .when(continue_enabled && !is_pending, |el| {
                                            el.cursor_pointer().hover(|s| s.opacity(0.92)).on_click(
                                                cx.listener(|app, _ev, _w, cx| {
                                                    app.onboarding_continue(cx);
                                                }),
                                            )
                                        })
                                        .when(!continue_enabled || is_pending, |el| {
                                            el.opacity(0.45)
                                        })
                                        .px_4()
                                        .py_1p5()
                                        .rounded(px(radius::CONTROL))
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.accent))
                                        .bg(ThemeTokens::color(tokens.accent))
                                        .focus(|s| {
                                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                        })
                                        .text_size(px(font_size::BUTTON))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.surface_canvas))
                                        .child(primary_label),
                                ),
                        ),
                ),
        )
}

fn render_agent_step(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let mode = app.state.setup.agent_mode;
    let save_default = app.state.setup.save_as_default;
    let default_error = app.state.setup.default_save_error.clone();

    div()
        .flex()
        .flex_col()
        .gap_4()
        // Mode switcher: CLI vs API key
        .child(
            div()
                .w_full()
                .p_0p5()
                .rounded(px(radius::CONTROL))
                .bg(ThemeTokens::color(tokens.surface_canvas))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .flex()
                .items_center()
                .gap_0p5()
                .child(
                    div()
                        .id("onboarding-mode-cli")
                        .cursor_pointer()
                        .flex_1()
                        .py_1p5()
                        .px_2()
                        .rounded(px(radius::ROW))
                        .when(mode == SetupAgentMode::Cli, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_raised))
                        })
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(if mode == SetupAgentMode::Cli {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(ThemeTokens::color(if mode == SetupAgentMode::Cli {
                            tokens.text_primary
                        } else {
                            tokens.text_secondary
                        }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child("Use an existing coding agent")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.clear_setup_secret_draft();
                            app.state.setup.agent_mode = SetupAgentMode::Cli;
                            app.state.setup.api_key_error = None;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("onboarding-mode-api")
                        .cursor_pointer()
                        .flex_1()
                        .py_1p5()
                        .px_2()
                        .rounded(px(radius::ROW))
                        .when(mode == SetupAgentMode::ApiKey, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_raised))
                        })
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(if mode == SetupAgentMode::ApiKey {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(ThemeTokens::color(if mode == SetupAgentMode::ApiKey {
                            tokens.text_primary
                        } else {
                            tokens.text_secondary
                        }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child("Use an API key")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.setup.agent_mode = SetupAgentMode::ApiKey;
                            app.state.setup.api_key_error = None;
                            app.state
                                .settings
                                .begin_api_key_entry(app.state.setup.selected_provider);
                            cx.notify();
                        })),
                ),
        )
        .child(match mode {
            SetupAgentMode::Cli => render_cli_choices(app, tokens, cx).into_any_element(),
            SetupAgentMode::ApiKey => render_api_key_choices(app, tokens, cx).into_any_element(),
        })
        // Explicit default toggle
        .child(
            div()
                .id("onboarding-save-default")
                .cursor_pointer()
                .px_3()
                .py_2()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Save as default for future chats"),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded(px(radius::ROW))
                        .bg(ThemeTokens::color(if save_default {
                            tokens.accent_soft
                        } else {
                            tokens.bg_pill
                        }))
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(if save_default {
                            tokens.accent_text
                        } else {
                            tokens.text_secondary
                        }))
                        .child(if save_default { "On" } else { "Off" }),
                )
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.setup.save_as_default = !app.state.setup.save_as_default;
                    cx.notify();
                })),
        )
        .when_some(default_error, |col, err| {
            col.child(
                div()
                    .p_3()
                    .rounded(px(radius::CONTROL))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.danger))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child(sanitize_single_line(&err)),
                    )
                    .child(
                        div()
                            .id("onboarding-retry-default")
                            .cursor_pointer()
                            .px_2p5()
                            .py_1()
                            .rounded(px(radius::CONTROL))
                            .bg(ThemeTokens::color(tokens.bg_pill))
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child("Retry")
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                if let Some(cmd) = app.state.build_save_setup_default_command() {
                                    app.send(cmd);
                                }
                                cx.notify();
                            })),
                    ),
            )
        })
}

fn render_cli_choices(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let mut rows: Vec<(BackendKind, Option<String>, String, &'static str, bool)> = Vec::new();
    for (backend, acp) in [(BackendKind::Claude, None), (BackendKind::Codex, None)] {
        let name = cli_display_name(backend, acp.as_deref());
        let (label, launchable) = if let Some(entry) = app.state.setup.cli_health(backend, None) {
            (
                setup_provider_status_label(&entry.status, true),
                !matches!(entry.status, ProviderHealthStatus::Unavailable { .. }),
            )
        } else {
            let avail = app.state.cli_backend_launchable(backend, None);
            (
                if avail {
                    "Sign-in unverified"
                } else {
                    "Not installed"
                },
                avail,
            )
        };
        rows.push((backend, acp, name, label, launchable));
    }
    for avail in &app.state.available_backends {
        if avail.backend == BackendKind::Acp
            && let Some(agent) = avail.acp_agent.clone()
        {
            let (label, launchable) =
                if let Some(entry) = app.state.setup.cli_health(BackendKind::Acp, Some(&agent)) {
                    (
                        setup_provider_status_label(&entry.status, true),
                        !matches!(entry.status, ProviderHealthStatus::Unavailable { .. }),
                    )
                } else {
                    (
                        if avail.available {
                            "Sign-in unverified"
                        } else {
                            "Not installed"
                        },
                        avail.available,
                    )
                };
            rows.push((
                BackendKind::Acp,
                Some(agent.clone()),
                agent,
                label,
                launchable,
            ));
        }
    }

    let selected_backend = app.state.setup.selected_backend;
    let selected_acp = app.state.setup.selected_acp_agent.clone();
    let selected_launchable = app
        .state
        .cli_backend_launchable(selected_backend, selected_acp.as_deref());
    let install_hint = (!selected_launchable).then(|| cli_install_hint(selected_backend));

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Your coding agent CLI manages sign-in and subscription terms."),
                )
                .child(
                    div()
                        .id("onboarding-check-again")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px_2p5()
                        .py_1()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_subtle))
                        .bg(ThemeTokens::color(tokens.surface_subtle))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Check again")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.setup.offline_notice = None;
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        })),
                ),
        )
        .children(rows.into_iter().enumerate().map(
            |(idx, (backend, acp, name, label, launchable))| {
                let selected = backend == selected_backend && acp == selected_acp;
                let config = &app.state.settings.parsed_config;
                let off = !config.route_enabled(backend, None, acp.as_deref());
                let label = match (off, selected) {
                    (true, true) => format!("{label} · Off; saving as default turns it on"),
                    (true, false) => format!("{label} · Off for new chats"),
                    (false, _) => label.to_string(),
                };
                div()
                    .id(("onboarding-cli-row", idx))
                    .cursor_pointer()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(px(radius::ROW))
                    .border_1()
                    .border_color(ThemeTokens::color(if selected {
                        tokens.accent
                    } else {
                        tokens.border_hairline
                    }))
                    .bg(ThemeTokens::color(if selected {
                        tokens.accent_soft
                    } else {
                        tokens.surface_subtle
                    }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.state.setup.selected_backend = backend;
                        app.state.setup.selected_acp_agent = acp.clone();
                        app.state.setup.selected_model = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(lucide_icon(
                                Icon::Terminal,
                                14.0,
                                if selected {
                                    tokens.accent_text
                                } else {
                                    tokens.text_secondary
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(font_size::BASE))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(sanitize_single_line(&name)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(if launchable {
                                tokens.text_secondary
                            } else {
                                tokens.warning
                            }))
                            .child(label),
                    )
            },
        ))
        .when_some(install_hint, |col, hint| {
            col.child(
                div()
                    .p_3()
                    .rounded(px(radius::ROW))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(hint),
            )
        })
        .when(selected_launchable, |col| {
            col.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(
                        "Local checks do not make paid API calls. Authentication is verified on your first request.",
                    ),
            )
        })
}

fn render_api_key_choices(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let selected = app.state.setup.selected_provider;
    let source = app
        .state
        .settings
        .provider_keys
        .iter()
        .find(|k| k.provider == selected)
        .map_or(ApiKeySource::None, |k| k.source);
    let masked = app.state.settings.masked_api_key();
    let saving = app.state.settings.saving_api_key;
    let key_error = app.state.setup.api_key_error.clone();
    let models = curated_catalog(&app.state.available_backends);
    let compatible_models: Vec<_> = models
        .into_iter()
        .filter(|m| m.backend == BackendKind::Native && m.provider == provider_brand(selected))
        .collect();
    let env_name = crate::state::SetupState::env_var_name(selected);

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    "Direct API usage is billed separately by your provider. Keys are stored in your OS keychain only when you click Save key.",
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .children(
                    [
                        LlmProviderKind::Anthropic,
                        LlmProviderKind::OpenAi,
                        LlmProviderKind::Gemini,
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(idx, provider)| {
                        let active = provider == selected;
                        div()
                            .id(("onboarding-provider-pill", idx))
                            .cursor_pointer()
                            .flex_1()
                            .py_1p5()
                            .px_2()
                            .rounded(px(radius::CONTROL))
                            .border_1()
                            .border_color(ThemeTokens::color(if active {
                                tokens.accent
                            } else {
                                tokens.border_hairline
                            }))
                            .bg(ThemeTokens::color(if active {
                                tokens.accent_soft
                            } else {
                                tokens.surface_subtle
                            }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(font_size::TRIGGER))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(ThemeTokens::color(if active {
                                tokens.accent_text
                            } else {
                                tokens.text_primary
                            }))
                            .child(provider_display_name(provider))
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                // Always clear unsubmitted secret draft when switching providers.
                                app.state.clear_setup_secret_draft();
                                app.state.setup.selected_provider = provider;
                                app.state.setup.selected_model = None;
                                app.state.setup.api_key_error = None;
                                app.state.settings.begin_api_key_entry(provider);
                                cx.notify();
                            }))
                    }),
                ),
        )
        .when(
            !app.state
                .settings
                .parsed_config
                .providers
                .is_enabled(&zeal_core::ProviderId::Native(selected)),
            |col| {
                col.child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.warning))
                        .child("Off for new chats. Saving it as default turns it on."),
                )
            },
        )
        .when(source == ApiKeySource::Environment, |col| {
            col.child(
                div()
                    .p_2p5()
                    .rounded(px(radius::ROW))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!(
                        "Overridden by environment variable {env_name}. Unset {env_name} to use a keychain entry instead."
                    )),
            )
        })
        .when(source == ApiKeySource::Keychain, |col| {
            col.child(
                div()
                    .p_2p5()
                    .rounded(px(radius::ROW))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("A key is configured in OS Keychain. Validation waits until your first request."),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("onboarding-api-key-input")
                        .cursor_text()
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .py_2()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(
                            if app.state.setup.focus == SetupFocus::ApiKey {
                                tokens.border_focus
                            } else {
                                tokens.border_subtle
                            },
                        ))
                        .bg(ThemeTokens::color(tokens.surface_canvas))
                        .flex()
                        .items_center()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(if masked.as_deref().is_some_and(|m| !m.is_empty()) {
                            tokens.text_primary
                        } else {
                            tokens.text_secondary
                        }))
                        .when(
                            app.state.setup.focus == SetupFocus::ApiKey
                                && masked.as_deref().is_none_or(str::is_empty),
                            |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                        )
                        .child(match masked.as_deref() {
                            Some(m) if !m.is_empty() => m.to_string(),
                            _ => format!("Paste {} API key…", provider_display_name(selected)),
                        })
                        .when(
                            app.state.setup.focus == SetupFocus::ApiKey
                                && masked.as_deref().is_some_and(|m| !m.is_empty()),
                            |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            if app.state.settings.api_key_entry.is_none() {
                                app.state
                                    .settings
                                    .begin_api_key_entry(app.state.setup.selected_provider);
                            }
                            app.state.setup.focus = SetupFocus::ApiKey;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("onboarding-save-key-btn")
                        .when(!saving, |el| el.cursor_pointer())
                        .when(saving, |el| el.opacity(0.45))
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_subtle))
                        .bg(ThemeTokens::color(tokens.surface_subtle))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(if saving { "Saving…" } else { "Save key" })
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            if !app.state.settings.saving_api_key {
                                app.state.setup.api_key_error = None;
                                app.submit_api_key(cx);
                            }
                        })),
                ),
        )
        .when_some(key_error, |col, err| {
            col.child(
                div()
                    .p_2p5()
                    .rounded(px(radius::ROW))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.danger))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.danger))
                    .child(sanitize_single_line(&err)),
            )
        })
        .when(!compatible_models.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("Model"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1p5()
                            .children(compatible_models.into_iter().enumerate().map(|(idx, spec)| {
                                let active = app.state.setup.selected_model.as_deref()
                                    == Some(spec.id.as_str());
                                let id = spec.id.clone();
                                div()
                                    .id(("onboarding-model-pill", idx))
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(radius::ROW))
                                    .border_1()
                                    .border_color(ThemeTokens::color(if active {
                                        tokens.accent
                                    } else {
                                        tokens.border_hairline
                                    }))
                                    .bg(ThemeTokens::color(if active {
                                        tokens.accent_soft
                                    } else {
                                        tokens.surface_subtle
                                    }))
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(if active {
                                        tokens.accent_text
                                    } else {
                                        tokens.text_primary
                                    }))
                                    .child(spec.display_name)
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.state.setup.selected_model = Some(id.clone());
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
        })
}

fn render_project_step(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let created_retry = app.state.setup.created_project_dir.clone();
    let create_error = app.state.setup.session_create_error.clone();
    let focus_override = match app.state.setup.focus {
        SetupFocus::ProjectName => Some(NewProjectField::Name),
        SetupFocus::ProjectFolder => Some(NewProjectField::Folder),
        _ => None,
    };
    if let Some(f) = focus_override {
        let _ = f;
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(palette_modal::render_new_project_form_fields(app, tokens, cx))
        .child(
            div()
                .p_3()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    "Zeal will work in this folder. In Supervised mode, you can review actions that need permission. Project tools and hooks require a separate trust decision.",
                ),
        )
        .when_some(created_retry, |col, path| {
            col.child(
                div()
                    .p_2p5()
                    .rounded(px(radius::ROW))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(format!(
                        "Folder already created at {}. Retry will open this folder without creating it again.",
                        sanitize_single_line(&path)
                    )),
            )
        })
        .when_some(create_error, |col, err| {
            col.child(
                div()
                    .p_2p5()
                    .rounded(px(radius::ROW))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.danger))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.danger))
                    .child(sanitize_single_line(&err)),
            )
        })
}

fn render_pending_step(app: &ZealGuiApp, tokens: &ThemeTokens) -> impl IntoElement {
    let target = app
        .state
        .setup
        .pending_project_root
        .as_deref()
        .map(sanitize_single_line)
        .unwrap_or_default();
    div()
        .py_6()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_size(px(font_size::BASE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child("Opening your project…"),
        )
        .when(!target.is_empty(), |col| {
            col.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .truncate()
                    .child(target),
            )
        })
}
