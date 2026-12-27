use super::{
    group_label, grouped_card, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, toggle_switch,
};
use crate::actions::sanitize_single_line;
use crate::settings_model::{OriginList, SettingsFocus, format_bytes};
use crate::theme::{ThemeTokens, radius};
use crate::views::{ZealGuiApp, caret_bar};
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_core::config::BrowserViewport;

impl ZealGuiApp {
    pub(crate) fn add_origin(&mut self, list: OriginList, cx: &mut Context<Self>) {
        if let Some(command) = self.state.settings.add_origin(list)
            && !self.send(command)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    fn remove_origin(&mut self, list: OriginList, entry: &str, cx: &mut Context<Self>) {
        if let Some(command) = self.state.settings.remove_origin(list, entry)
            && !self.send(command)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    fn select_browser(&mut self, path: Option<&str>, cx: &mut Context<Self>) {
        if let Some(command) = self.state.settings.select_browser(path)
            && !self.send(command)
        {
            self.state.settings.saving_config = false;
        }
        cx.notify();
    }

    fn click_clear_profile(&mut self, cx: &mut Context<Self>) {
        let workspace = self.state.workspace_root.clone();
        let commands = self.state.settings.click_clear_profile(&workspace);
        if !self.send_commands(commands) {
            self.state.settings.feedback_message =
                Some("The profile was not cleared: the daemon is not connected.".to_string());
            self.state.settings.feedback_is_error = true;
        }
        cx.notify();
    }
}

fn note(text: impl Into<String>, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .px_4()
        .py_2p5()
        .text_xs()
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(text.into())
}

fn toggle_row(
    id: &'static str,
    title: &str,
    description: &str,
    key: &'static str,
    on: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    setting_row(
        title,
        Some(description),
        toggle_switch((id, 0), on, tokens).on_click(cx.listener(move |app, _ev, _w, cx| {
            let next = if on { "false" } else { "true" };
            app.set_config_value("browser", key, next, cx);
        })),
        tokens,
    )
}

/// Two values of one key, each as `(label, TOML literal, selected)`.
fn choice_row(
    id: &'static str,
    title: &str,
    key: &'static str,
    choices: [(&str, &'static str, bool); 2],
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let mut group = segmented_group(tokens);
    for (index, (label, literal, selected)) in choices.into_iter().enumerate() {
        group = group.child(segment_pill((id, index), label, selected, tokens).on_click(
            cx.listener(move |app, _ev, _w, cx| {
                app.set_config_value("browser", key, literal, cx);
            }),
        ));
    }
    setting_row(title, None, group, tokens)
}

fn origin_card(
    app: &ZealGuiApp,
    list: OriginList,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let settings = &app.state.settings;
    let (entries, input, focus, input_id, remove_id, add_id) = match list {
        OriginList::Allowed => (
            &settings.parsed_config.browser.allowed_origins,
            &settings.allowed_origin_input,
            SettingsFocus::AllowedOrigin,
            "br-allowed-input",
            "br-allowed-remove",
            "br-allowed-add",
        ),
        OriginList::Blocked => (
            &settings.parsed_config.browser.blocked_origins,
            &settings.blocked_origin_input,
            SettingsFocus::BlockedOrigin,
            "br-blocked-input",
            "br-blocked-remove",
            "br-blocked-add",
        ),
    };
    let focused = settings.focus == focus;

    let mut card = grouped_card(tokens);
    for (index, entry) in entries.iter().enumerate() {
        let removed = entry.clone();
        card = card
            .child(setting_row(
                sanitize_single_line(entry),
                None,
                option_pill((remove_id, index), "Remove", false, tokens).on_click(
                    cx.listener(move |app, _ev, _w, cx| app.remove_origin(list, &removed, cx)),
                ),
                tokens,
            ))
            .child(row_divider(tokens));
    }

    let field = div()
        .id(input_id)
        .cursor_text()
        .flex_1()
        .min_w_0()
        .h(px(30.0))
        .px_2p5()
        .rounded(px(radius::CONTROL))
        .when(focused, |field| {
            field
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_focus))
        })
        .bg(ThemeTokens::color(tokens.surface_canvas))
        .flex()
        .items_center()
        .text_xs()
        .text_color(ThemeTokens::color(if input.is_empty() {
            tokens.text_muted
        } else {
            tokens.text_primary
        }))
        .when(focused && input.is_empty(), |row| {
            row.child(caret_bar(app.caret_visible, 13.0, tokens))
        })
        .child(if input.is_empty() {
            "host or host:port".to_string()
        } else {
            sanitize_single_line(input)
        })
        .when(focused && !input.is_empty(), |row| {
            row.child(caret_bar(app.caret_visible, 13.0, tokens))
        })
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            app.state.settings.focus = focus;
            cx.notify();
        }));

    card.child(
        div()
            .px_4()
            .py_3()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(field)
            .child(
                option_pill((add_id, 0), "Add", false, tokens)
                    .on_click(cx.listener(move |app, _ev, _w, cx| app.add_origin(list, cx))),
            ),
    )
}

pub(super) fn render_browser_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let browser = &settings.parsed_config.browser;

    let choices = settings.browser_choices();
    let chosen = choices
        .iter()
        .find(|choice| choice.selected)
        .and_then(|choice| choice.path.as_deref())
        .map_or_else(
            || "The first installed browser that is found.".to_string(),
            sanitize_single_line,
        );
    let mut selector = div().flex().flex_row().flex_wrap().gap_1();
    for (index, choice) in choices.into_iter().enumerate() {
        let path = choice.path;
        selector = selector.child(
            option_pill(
                ("br-exe", index),
                &sanitize_single_line(&choice.label),
                choice.selected,
                tokens,
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.select_browser(path.as_deref(), cx);
            })),
        );
    }

    let workspace = &app.state.workspace_root;
    let size = match &settings.browser_info {
        None => "Checking the size…".to_string(),
        Some((_, None)) => "No profile stored.".to_string(),
        Some((_, Some(bytes))) => format!("{} stored.", format_bytes(*bytes)),
    };
    let profile = if workspace.is_empty() {
        note("Open a workspace to clear its browser profile.", tokens)
    } else {
        let armed = settings.clear_profile_armed(workspace);
        let label = if armed {
            "Click again to delete"
        } else {
            "Clear profile"
        };
        setting_row(
            "Browser profile of this workspace",
            Some(&format!(
                "{}: {size} Clearing deletes cookies, logins and site data.",
                sanitize_single_line(workspace)
            )),
            option_pill(("br-clear", 0), label, armed, tokens)
                .on_click(cx.listener(|app, _ev, _w, cx| app.click_clear_profile(cx))),
            tokens,
        )
    };

    let general = grouped_card(tokens)
        .child(toggle_row(
            "br-enabled",
            "Browser tools",
            "Let agents open and operate web pages, behind the permission prompts.",
            "enabled",
            browser.enabled,
            tokens,
            cx,
        ))
        .child(row_divider(tokens))
        .child(setting_row("Browser", Some(&chosen), selector, tokens))
        .child(row_divider(tokens))
        .child(choice_row(
            "br-viewport",
            "Viewport",
            "viewport",
            [
                (
                    "Desktop",
                    "\"desktop\"",
                    browser.viewport == BrowserViewport::Desktop,
                ),
                (
                    "Mobile",
                    "\"mobile\"",
                    browser.viewport == BrowserViewport::Mobile,
                ),
            ],
            tokens,
            cx,
        ))
        .child(row_divider(tokens))
        .child(choice_row(
            "br-headless",
            "Browser window",
            "headless",
            [
                ("Headless", "true", browser.headless),
                ("Visible", "false", !browser.headless),
            ],
            tokens,
            cx,
        ))
        .child(row_divider(tokens))
        .child(toggle_row(
            "br-ephemeral",
            "Ephemeral profile",
            "Start with an empty profile and delete it when the browser closes.",
            "ephemeral_profile",
            browser.ephemeral_profile,
            tokens,
            cx,
        ))
        .child(row_divider(tokens))
        .child(toggle_row(
            "br-errors",
            "Attach page errors",
            "Add new console errors and failed requests to the agent's browser results.",
            "attach_errors",
            browser.attach_errors,
            tokens,
            cx,
        ));

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Browser",
            "The browser that agents use and that the Browser tab shows.",
            tokens,
        ))
        .child(
            grouped_card(tokens)
                .child(note(
                    "Running JavaScript in a page asks first, also in Auto-Workspace mode and on local pages. Only YOLO mode skips the question, on pages that are already approved.",
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(note(
                    "Turning the browser tools off or on and changes to the two address lists apply at once. The other settings apply at the next browser start.",
                    tokens,
                )),
        )
        .child(group_label("General", tokens))
        .child(general)
        .child(group_label("Allowed origins", tokens))
        .child(origin_card(app, OriginList::Allowed, tokens, cx))
        .child(group_label("Blocked origins", tokens))
        .child(origin_card(app, OriginList::Blocked, tokens, cx))
        .child(group_label("Profile data", tokens))
        .child(grouped_card(tokens).child(profile))
}
