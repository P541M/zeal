//! First-run connection choices and project setup.
use super::Loading;
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon, provider_logo};
use crate::models::{ProviderBrand, curated_catalog};
use crate::state::{
    GuiState, NewProjectField, NewProjectMode, SetupAgentMode, SetupFocus, SetupStep,
    setup_provider_entry_status_label,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, palette_modal, provider_login};
use crate::zeal_mark::{
    LAUNCH_FINAL_SIZE_PX, LAUNCH_TOTAL_DURATION, ZealMark, sample_launch_content,
};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use std::time::Instant;
use zeal_protocol::{
    ApiKeySource, BackendKind, LlmProviderKind, ProviderHealthStatus, SetupStatus,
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

/// Claude Code and Codex have an install panel; an ACP agent only gets this.
const ACP_INSTALL_HINT: &str = "Install the configured ACP executable or update its path in config.toml, then click Check again.";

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

    let reduced = app.state.appearance.reduced_motion;
    let content = if let Some(reason) = &app.state.disconnected {
        div()
            .max_w(px(DIALOG_MAX_WIDTH))
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .text_color(ThemeTokens::color(tokens.text_primary))
            .when(app.state.reconnecting, |el| {
                el.child(Loading::new("Reconnecting…", 74., tokens, reduced))
            })
            .when(!app.state.reconnecting, |el| {
                el.text_size(px(font_size::BASE))
                    .child(app.state.shown(&sanitize_single_line(reason)))
                    .when(!app.no_daemon && app.state.can_reconnect, |el| {
                        el.child(
                            div()
                                .id("setup-reconnect")
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                .cursor_pointer()
                                .p_2()
                                .rounded(px(radius::CONTROL))
                                .bg(ThemeTokens::color(tokens.surface_raised))
                                .child("Reconnect")
                                .on_click(cx.listener(|app, _, _, cx| app.reconnect_daemon(cx))),
                        )
                    })
            })
            .into_any_element()
    } else if resolving {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .when(!app.setup_failed, |el| {
                let mut loading = Loading::new("Checking local setup…", 74., tokens, reduced);
                if !app.state.setup.skip_requested_while_resolving {
                    loading.action = Some(
                        div()
                            .id("setup-later")
                            .cursor_pointer()
                            .p_2()
                            .rounded(px(radius::CONTROL))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                            .child("Set up later")
                            .on_click(cx.listener(|app, _, _, cx| app.skip_onboarding(cx)))
                            .into_any_element(),
                    );
                }
                el.child(loading)
            })
            .when(app.setup_failed, |el| {
                el.child(
                    div()
                        .id("setup-retry")
                        .cursor_pointer()
                        .p_2()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Couldn’t check local setup. Retry")
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.retry_setup(cx);
                        })),
                )
            })
            .into_any_element()
    } else if step == SetupStep::Welcome {
        render_welcome(app, tokens, cx).into_any_element()
    } else {
        render_dialog(app, tokens, progress, cx).into_any_element()
    };

    div()
        .id("onboarding-backdrop")
        .overflow_y_scroll()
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

#[derive(Default)]
pub(super) enum Intro {
    #[default]
    Ready,
    Playing(Instant, f32, f32),
    Done,
}

impl Intro {
    pub(super) fn frame(
        &mut self,
        now: Instant,
        eligible: bool,
        reduced: bool,
        w: f32,
        h: f32,
    ) -> Option<Instant> {
        if eligible && !reduced {
            match *self {
                Self::Ready => {
                    *self = Self::Playing(now, w, h);
                    return Some(now);
                }
                Self::Playing(start, x, y)
                    if (x, y) == (w, h) && now.duration_since(start) < LAUNCH_TOTAL_DURATION =>
                {
                    return Some(start);
                }
                _ => {}
            }
        }
        *self = Self::Done;
        None
    }
}

fn render_welcome(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let (mark, elapsed) = match app.intro {
        Intro::Playing(start, ..) => (ZealMark::launch(start), start.elapsed()),
        _ => (ZealMark::rest(LAUNCH_FINAL_SIZE_PX), LAUNCH_TOTAL_DURATION),
    };
    let reveal = |index| {
        let pose = sample_launch_content(elapsed, index, false);
        div()
            .relative()
            .top(px(pose.translate_y_px))
            .opacity(pose.opacity)
            .when(pose.opacity == 0., |el| el.invisible())
    };
    let primary = ThemeTokens::color(tokens.text_primary);
    let secondary = ThemeTokens::color(tokens.text_secondary);
    let hover = ThemeTokens::color(tokens.bg_pill);
    let focus = ThemeTokens::color(tokens.border_focus);
    let setup = &app.state.setup;
    let choice = |index, mode, icon, title: &'static str, detail: &'static str| {
        let focused = setup.focus == SetupFocus::Primary && setup.agent_mode == mode;
        reveal(index)
            .id(("welcome-choice", index))
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .rounded(px(radius::ROW))
            .px_4()
            .py_3()
            .cursor_pointer()
            .border_1()
            .border_color(if focused {
                focus
            } else {
                ThemeTokens::color(tokens.border_subtle)
            })
            .bg(ThemeTokens::color(tokens.surface_raised))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.border_color(focus))
            .child(lucide_icon(icon, 18., tokens.text_primary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(secondary)
                            .child(detail),
                    ),
            )
            .child(lucide_icon(Icon::ChevronRight, 15., tokens.text_secondary))
            .on_click(cx.listener(move |app, _, _, cx| {
                app.state.setup.agent_mode = mode;
                app.onboarding_continue(cx);
            }))
    };
    div()
        .id("welcome-column")
        .w_full()
        .max_w(px(392.))
        .flex()
        .flex_col()
        .items_center()
        .text_color(primary)
        .text_size(px(font_size::BASE))
        .child(mark.foreground(tokens))
        .child(
            reveal(0)
                .mt_5()
                .text_size(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("Welcome to Zeal"),
        )
        .child(
            reveal(1)
                .mt_1()
                .mb_5()
                .text_color(secondary)
                .child("Choose how you’d like to connect."),
        )
        .child(choice(
            2,
            SetupAgentMode::Cli,
            Icon::Terminal,
            "Connect a coding agent",
            "Use Codex, Claude Code or another CLI.",
        ))
        .child(
            choice(
                3,
                SetupAgentMode::ApiKey,
                Icon::KeyRound,
                "Use an API key",
                "Connect directly with your provider.",
            )
            .mt_2(),
        )
        .child(
            reveal(4)
                .id("welcome-skip")
                .mt_4()
                .px_3()
                .py_1()
                .cursor_pointer()
                .rounded(px(radius::CONTROL))
                .text_size(px(font_size::TRIGGER))
                .text_color(secondary)
                .when(setup.focus == SetupFocus::Skip, |s| {
                    s.bg(hover).text_color(primary)
                })
                .hover(move |s| s.text_color(primary).bg(hover))
                .child(if setup.manual_reopen {
                    "Close"
                } else {
                    "Set up later in Settings"
                })
                .on_click(cx.listener(|app, _, _, cx| app.skip_onboarding(cx))),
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
        SetupStep::Pending => "Project",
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
        SetupStep::Pending => "Continue",
        SetupStep::Welcome => "Get started",
        SetupStep::Done => "Done",
    };
    let status_error = app.state.setup.status_save_error.clone();
    let summary_text = (step == SetupStep::Agent).then(|| selected_summary(&app.state));
    div()
        .id("onboarding-dialog")
        .w_full()
        .max_w(px(DIALOG_MAX_WIDTH))
        .max_h_full()
        .min_h_0()
        .opacity(progress)
        .mt(px((1.0 - progress) * 10.0))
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
                    SetupStep::Agent => render_agent_step(app, tokens, cx).into_any_element(),
                    SetupStep::Project => render_project_step(app, tokens, cx).into_any_element(),
                    SetupStep::Pending if status_error.is_none() => {
                        render_pending_step(app, tokens).into_any_element()
                    }
                    SetupStep::Pending => div().into_any_element(),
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
                                        app.state.shown(&sanitize_single_line(&err))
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
                                        if let Some(cmd) =
                                            app.state.build_save_setup_status_command(target)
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
                                .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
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
                                .when(!continue_enabled || is_pending, |el| el.opacity(0.45))
                                .px_4()
                                .py_1p5()
                                .rounded(px(radius::CONTROL))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.accent))
                                .bg(ThemeTokens::color(tokens.accent))
                                .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                                .text_size(px(font_size::BUTTON))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.surface_canvas))
                                .child(primary_label),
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
                        .child("Coding agent")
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
                            .child(app.state.shown(&sanitize_single_line(&err))),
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
                setup_provider_entry_status_label(entry, true),
                !matches!(entry.status, ProviderHealthStatus::Unavailable { .. }),
            )
        } else {
            let avail = app.state.cli_backend_launchable(backend, None);
            (
                if avail {
                    "Sign-in not verified"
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
                        setup_provider_entry_status_label(entry, true),
                        !matches!(entry.status, ProviderHealthStatus::Unavailable { .. }),
                    )
                } else {
                    (
                        if avail.available {
                            "Sign-in not verified"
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
    let health = app
        .state
        .setup
        .cli_health(selected_backend, selected_acp.as_deref());
    let billing = app
        .state
        .setup
        .offline_notice
        .as_deref()
        .unwrap_or_else(|| {
            crate::provider_login::cli_billing_note(health.and_then(|entry| entry.sign_in))
        })
        .to_owned();
    let install_hint =
        (!selected_launchable && selected_backend == BackendKind::Acp).then_some(ACP_INSTALL_HINT);
    let docs_url = install_hint
        .and_then(|_| health?.setup.as_ref())
        .map(|setup| setup.docs_url.clone());
    let setup_panel = health.and_then(|entry| {
        let salt = 100 + usize::from(selected_backend == BackendKind::Codex);
        provider_login::render_cli_setup_panel(app, entry, true, salt, tokens, cx)
    });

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
                        .child(billing),
                )
                .when(app.checking_providers, |el| {
                    el.child(Loading::new("Checking agents…", 16., tokens, app.state.appearance.reduced_motion))
                })
                .when(!app.checking_providers, |el| el.child(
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
                            app.check_agents();
                            cx.notify();
                        })),
                )),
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
                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                    .active(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                    .cursor_pointer()
                    .w_full()
                    .px_3()
                    .py_1p5()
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
                            .child(match backend {
                                BackendKind::Claude => provider_logo(ProviderBrand::ClaudeCode, 16., tokens.text_primary),
                                BackendKind::Codex => provider_logo(ProviderBrand::Codex, 16., tokens.text_primary),
                                _ => lucide_icon(Icon::Terminal, 16., tokens.text_secondary),
                            })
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
                                tokens.text_primary
                            } else {
                                tokens.text_secondary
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
                    .child(hint)
                    .when_some(docs_url, |hint, url| {
                        hint.child(
                            div()
                                .id("onboarding-agent-docs")
                                .tab_index(0)
                                .focus(provider_login::focus_style(tokens))
                                .mt_1()
                                .cursor_pointer()
                                .text_color(ThemeTokens::color(tokens.accent_text))
                                .child("Open instructions")
                                .on_click(
                                    cx.listener(move |_app, _ev, _w, cx| cx.open_url(&url)),
                                ),
                        )
                    }),
            )
        })
        .when_some(setup_panel, |col, panel| col.child(panel))
        .when(
            selected_launchable
                && selected_acp.is_none()
                && matches!(selected_backend, BackendKind::Claude | BackendKind::Codex),
            |col| {
                let sign_in = app
                    .state
                    .setup
                    .cli_health(selected_backend, None)
                    .and_then(|entry| entry.sign_in);
                col.child(provider_login::render_provider_login_panel(
                    app,
                    selected_backend,
                    sign_in,
                    true,
                    100 + usize::from(selected_backend == BackendKind::Codex),
                    tokens,
                    cx,
                ))
            },
        )
        .when(selected_launchable, |col| {
            col.child(
                div()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(
                        "Local checks do not make paid API calls. Sign in above or verify status with Check again.",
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
    let models = curated_catalog(&app.state.available_backends, &[]);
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
                    "Your provider bills API usage separately. Save key stores it in your OS keychain.",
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
                            .gap_1().child(provider_logo(provider_brand(provider),15.,tokens.text_primary)).child(provider_display_name(provider))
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
                    .child(app.state.shown(&sanitize_single_line(&err))),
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
                        app.state.shown_name(&sanitize_single_line(&path))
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
                    .child(app.state.shown(&sanitize_single_line(&err))),
            )
        })
}

fn render_pending_step(app: &ZealGuiApp, tokens: &ThemeTokens) -> impl IntoElement {
    div().flex().justify_center().child(Loading::new(
        "Opening your project…",
        40.,
        tokens,
        app.state.appearance.reduced_motion,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    #[test]
    fn intro_is_one_shot_and_settles_on_interruption() {
        let now = Instant::now();
        let mut intro = Intro::default();
        assert_eq!(intro.frame(now, true, false, 800., 600.), Some(now));
        assert_eq!(intro.frame(now, true, false, 790., 600.), None);
        assert_eq!(intro.frame(now, true, false, 800., 600.), None);
        for (eligible, reduced) in [(false, false), (true, true)] {
            let mut intro = Intro::default();
            assert_eq!(intro.frame(now, eligible, reduced, 800., 600.), None);
            assert_eq!(intro.frame(now, true, false, 800., 600.), None);
        }
        let mut intro = Intro::default();
        intro.frame(now, true, false, 800., 600.);
        assert_eq!(
            intro.frame(now + LAUNCH_TOTAL_DURATION, true, false, 800., 600.),
            None
        );
    }
}
