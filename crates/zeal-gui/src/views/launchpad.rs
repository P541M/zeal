//! Centered launchpad canvas: onboarding project picker before a valid workspace
//! is selected, and the ~720px New-Chat composer once a project is open.

use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::models::has_any_connected_provider;
use crate::state::{NewProjectMode, ONBOARDING_STARTER_PROMPT, SetupStep};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, composer};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::ClientCommand;

pub(crate) fn render_launchpad(
    app: &ZealGuiApp,
    conversation_w: f32,
    conversation_h: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    if !app.state.has_workspace() {
        return render_project_picker(app, tokens, cx).into_any_element();
    }
    let show_starter =
        app.state.setup.show_starter_suggestion && app.state.composer_text.trim().is_empty();
    let needs_agent = !has_any_connected_provider(
        &app.state.settings.provider_keys,
        &app.state.available_backends,
    );
    let composer_budget = composer::compute_composer_viewport(&composer::ComposerViewportInput {
        conversation_w,
        conversation_h,
        rem_size_px: app.state.appearance.rem_size_px(),
        compact: app.state.appearance.density.is_compact(),
        is_launchpad: true,
        has_launchpad_pills: show_starter || needs_agent,
        has_pending_approval: false,
        has_session_plan: false,
        has_provider_off_notice: app.state.provider_off_notice().is_some(),
        has_attachments: !app.state.attached_files.is_empty(),
    });

    div()
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px_6()
        .py_4()
        .child(
            div()
                .w_full()
                .min_w_0()
                .max_w(px(720.0))
                .flex()
                .flex_col()
                .gap_3()
                .child(composer::render_composer(app, composer_budget, tokens, cx))
                .when(show_starter || needs_agent, |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .when(show_starter, |row| {
                                row.child(
                                    div()
                                        .id("onboarding-starter-prompt")
                                        .cursor_pointer()
                                        .px_3()
                                        .py_1p5()
                                        .rounded(px(radius::CONTROL))
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.border_hairline))
                                        .bg(ThemeTokens::color(tokens.surface_subtle))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(ONBOARDING_STARTER_PROMPT)
                                        .on_click(cx.listener(|app, _ev, _w, cx| {
                                            app.state.apply_starter_prompt_suggestion();
                                            app.composer_reveal_caret = true;
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(needs_agent, |row| {
                                row.child(
                                    div()
                                        .id("launchpad-connect-agent")
                                        .cursor_pointer()
                                        .px_3()
                                        .py_1p5()
                                        .rounded(px(radius::CONTROL))
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.border_subtle))
                                        .bg(ThemeTokens::color(tokens.surface_subtle))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child("Connect an agent")
                                        .on_click(cx.listener(|app, _ev, _w, cx| {
                                            app.state.open_setup_from_settings();
                                            app.state.set_setup_step(SetupStep::Agent);
                                            app.send(ClientCommand::CheckProviderHealth);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                }),
        )
        .into_any_element()
}

fn render_project_picker(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let needs_agent = !has_any_connected_provider(
        &app.state.settings.provider_keys,
        &app.state.available_backends,
    );
    let recent: Vec<(String, String, String)> = app
        .state
        .recent_valid_project_sessions(5)
        .into_iter()
        .map(|s| {
            let name = std::path::Path::new(&s.workspace_root)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| s.workspace_root.clone());
            (
                s.session_id.clone(),
                app.state.shown_project(&s.workspace_root, &name),
                app.state.shown_name(&s.workspace_root),
            )
        })
        .collect();

    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px_6()
        .child(
            div()
                .id("onboarding-project-picker")
                .w_full()
                .min_w_0()
                .max_w(px(560.0))
                .p_6()
                .rounded(px(radius::MODAL))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.surface_raised))
                .flex()
                .flex_col()
                .gap_5()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(lucide_icon(Icon::FolderOpen, 18.0, tokens.accent))
                                .child(
                                    div()
                                        .text_size(px(font_size::PAGE_TITLE))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child("Choose a project"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(
                                    "Zeal scopes chats, tools, and checkpoints to a project folder \
                                     — never your home folder or drive root.",
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .id("onboarding-open-project-btn")
                                .cursor_pointer()
                                .px_4()
                                .py_2()
                                .rounded(px(radius::CONTROL))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.accent))
                                .bg(ThemeTokens::color(tokens.accent))
                                .hover(|s| s.opacity(0.9))
                                .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(px(font_size::BUTTON))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.surface_canvas))
                                .child(lucide_icon(Icon::FolderOpen, 14.0, tokens.surface_canvas))
                                .child("Open project folder")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.open_new_project_modal_in_mode(
                                        NewProjectMode::OpenExisting,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            div()
                                .id("onboarding-create-project-btn")
                                .cursor_pointer()
                                .px_4()
                                .py_2()
                                .rounded(px(radius::CONTROL))
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_subtle))
                                .bg(ThemeTokens::color(tokens.surface_subtle))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                .focus(|s| s.border_color(ThemeTokens::color(tokens.border_focus)))
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(px(font_size::BUTTON))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(lucide_icon(Icon::FolderPlus, 14.0, tokens.text_secondary))
                                .child("Create new project")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.open_new_project_modal_in_mode(
                                        NewProjectMode::CreateNew,
                                        cx,
                                    );
                                })),
                        )
                        .when(needs_agent, |row| {
                            row.child(
                                div()
                                    .id("picker-connect-agent-btn")
                                    .cursor_pointer()
                                    .px_4()
                                    .py_2()
                                    .rounded(px(radius::CONTROL))
                                    .border_1()
                                    .border_color(ThemeTokens::color(tokens.border_subtle))
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                    .focus(|s| {
                                        s.border_color(ThemeTokens::color(tokens.border_focus))
                                    })
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(px(font_size::BUTTON))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(lucide_icon(Icon::Sparkles, 14.0, tokens.accent))
                                    .child("Connect an agent")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.open_setup_from_settings();
                                        app.state.set_setup_step(SetupStep::Agent);
                                        app.send(ClientCommand::CheckProviderHealth);
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when(!recent.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .pt_2()
                            .border_t_1()
                            .border_color(ThemeTokens::color(tokens.border_hairline))
                            .child(
                                div()
                                    .text_size(px(font_size::SECTION_HEADER))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Recent projects"),
                            )
                            .children(recent.into_iter().enumerate().map(
                                |(idx, (session_id, name, path))| {
                                    div()
                                        .id(("onboarding-recent-project", idx))
                                        .cursor_pointer()
                                        .w_full()
                                        .px_2p5()
                                        .py_2()
                                        .rounded(px(radius::ROW))
                                        .border_1()
                                        .border_color(ThemeTokens::color(0x00000000))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                        .focus(|s| {
                                            s.border_color(ThemeTokens::color(tokens.border_focus))
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                                            app.switch_to_session(session_id.clone(), cx);
                                        }))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(font_size::BASE))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .child(sanitize_single_line(&name)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(font_size::TRIGGER))
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child(sanitize_single_line(&path)),
                                        )
                                },
                            )),
                    )
                }),
        )
}
