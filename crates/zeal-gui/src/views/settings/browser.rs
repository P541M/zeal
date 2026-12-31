use super::{
    group_label, grouped_card, icon_pill, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row, stepper_pill, toggle_switch,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::{
    NewTabChoice, OriginList, SettingsFocus, SettingsSection, format_bytes, next_zoom,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::palette_modal::editable_text_window;
use crate::views::{
    SINGLE_LINE_FIELD_HEIGHT_PX, SINGLE_LINE_FIELD_INSET_X_PX, SingleLineContent, ZealGuiApp,
    single_line_field,
};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_core::config::{BrowserViewport, LinkTarget, SearchProvider};
use zeal_protocol::ClientCommand;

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

    pub(crate) fn save_new_tab_url(&mut self, cx: &mut Context<Self>) {
        let command = self.state.settings.save_new_tab_url();
        self.send_setting(command, cx);
    }

    fn send_setting(&mut self, command: Option<ClientCommand>, cx: &mut Context<Self>) {
        if let Some(command) = command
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

    pub(super) fn click_clear_profile(&mut self, cx: &mut Context<Self>) {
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
        .text_xs()
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(text.into())
}

#[allow(clippy::too_many_arguments)]
fn toggle_row(
    app: &ZealGuiApp,
    id: &'static str,
    title: &str,
    description: &str,
    key: &'static str,
    on: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    setting_row(
        app,
        title,
        Some(description),
        toggle_switch((id, 0), on, tokens).on_click(cx.listener(move |app, _ev, _w, cx| {
            let next = if on { "false" } else { "true" };
            app.set_config_value("browser", key, next, cx);
        })),
        tokens,
    )
}

/// The values of one key, each as `(label, TOML literal, selected)`.
fn choice_group<const N: usize>(
    id: &'static str,
    key: &'static str,
    choices: [(&str, &'static str, bool); N],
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
    group
}

/// A setting whose control moves below the text when both do not fit side by side.
fn wrapping_row(
    app: &ZealGuiApp,
    title: &'static str,
    description: &'static str,
    control: impl IntoElement,
    tokens: &ThemeTokens,
) -> gpui::Div {
    super::search_row(app, title, tokens)
        .w_full()
        .px(px(14.0))
        .py(px(12.0))
        .rounded(px(radius::ROW))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w(px(220.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(description),
                ),
        )
        .child(div().flex_shrink_0().child(control))
}

/// A one-line text field of the browser settings, sharing rendering metrics
/// and caret baseline with the Add Project modal.
fn text_field(
    app: &ZealGuiApp,
    id: &'static str,
    text: &str,
    placeholder: &str,
    focus: SettingsFocus,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Stateful<gpui::Div> {
    let focused = app.state.settings.focus == focus;
    let sanitized = sanitize_single_line(text);
    let content = if sanitized.is_empty() {
        SingleLineContent::Placeholder(placeholder.to_string())
    } else if focused {
        let win = editable_text_window(&sanitized, sanitized.len(), 64);
        SingleLineContent::FocusedWindow {
            before: win.before,
            after: win.after,
        }
    } else {
        SingleLineContent::Text(sanitized)
    };
    single_line_field(id, content, focused, false, app.caret_visible, tokens).on_click(cx.listener(
        move |app, _ev, _w, cx| {
            app.state.settings.focus = focus;
            cx.notify();
        },
    ))
}

fn aligned_field_button(
    id: (&'static str, usize),
    label: &'static str,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    option_pill(id, label, false, tokens)
        .h(px(SINGLE_LINE_FIELD_HEIGHT_PX))
        .px(px(SINGLE_LINE_FIELD_INSET_X_PX))
        .flex()
        .items_center()
        .justify_center()
}

fn zoom_row(app: &ZealGuiApp, tokens: &ThemeTokens, cx: &mut Context<ZealGuiApp>) -> gpui::Div {
    let zoom = app.state.settings.parsed_config.browser.zoom_percent;
    let step = |index, icon, up, cx: &mut Context<ZealGuiApp>| {
        let pill = icon_pill(("br-zoom", index), icon, tokens);
        if next_zoom(zoom, up).is_none() {
            return pill.cursor_default().opacity(0.4);
        }
        pill.on_click(cx.listener(move |app, _ev, _w, cx| {
            let command = app.state.settings.step_zoom(up);
            app.send_setting(command, cx);
        }))
    };
    let stepper = stepper_pill(
        format!("{zoom}%"),
        step(0, Icon::Minus, false, cx),
        step(1, Icon::Plus, true, cx),
        tokens,
    );
    let reset = option_pill(("br-zoom-reset", 0), "Reset", false, tokens);
    let reset = if zoom == 100 {
        reset.cursor_default().opacity(0.4)
    } else {
        reset.on_click(cx.listener(|app, _ev, _w, cx| {
            app.remove_config_key("browser", "zoom_percent", cx);
        }))
    };
    wrapping_row(
        app,
        "Default zoom",
        "Applies to every page, also while an agent uses it.",
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(stepper)
            .child(reset),
        tokens,
    )
}

fn browsing_card(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let settings = &app.state.settings;
    let browser = &settings.parsed_config.browser;
    let links = browser.open_links;
    let search = browser.search_provider;
    let new_tab = settings.new_tab_choice();

    let mut tabs = segmented_group(tokens);
    for (index, (label, choice)) in [
        ("Google", NewTabChoice::Google),
        ("Blank", NewTabChoice::Blank),
        ("Custom", NewTabChoice::Custom),
    ]
    .into_iter()
    .enumerate()
    {
        tabs = tabs.child(
            segment_pill(("br-newtab", index), label, new_tab == choice, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    let command = app.state.settings.select_new_tab(choice);
                    app.send_setting(command, cx);
                }),
            ),
        );
    }

    let mut card = grouped_card(tokens)
        .child(wrapping_row(
            app,
            "Open web links in",
            "Zeal's browser has its own profile, so you may need to sign in.",
            choice_group(
                "br-links",
                "open_links",
                [
                    ("System browser", "\"system\"", links == LinkTarget::System),
                    (
                        "Zeal browser",
                        "\"embedded\"",
                        links == LinkTarget::Embedded,
                    ),
                ],
                tokens,
                cx,
            ),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(wrapping_row(
            app,
            "Search engine",
            "Used when you press Enter on text that is not an address.",
            choice_group(
                "br-search",
                "search_provider",
                [
                    ("Google", "\"google\"", search == SearchProvider::Google),
                    (
                        "DuckDuckGo",
                        "\"duckduckgo\"",
                        search == SearchProvider::DuckDuckGo,
                    ),
                    ("Bing", "\"bing\"", search == SearchProvider::Bing),
                    ("Brave", "\"brave\"", search == SearchProvider::Brave),
                ],
                tokens,
                cx,
            ),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(wrapping_row(
            app,
            "New tab page",
            "A public page keeps local pages closed in the other chats of this project.",
            tabs,
            tokens,
        ));
    if new_tab == NewTabChoice::Custom {
        card = card.child(
            div()
                .px(px(14.0))
                .pb_3()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(text_field(
                    app,
                    "br-newtab-input",
                    settings.new_tab_input(),
                    "https://example.com",
                    SettingsFocus::NewTabUrl,
                    tokens,
                    cx,
                )))
                .child(
                    aligned_field_button(("br-newtab-save", 0), "Save", tokens)
                        .on_click(cx.listener(|app, _ev, _w, cx| app.save_new_tab_url(cx))),
                ),
        );
    }
    card.child(row_divider(tokens))
        .child(zoom_row(app, tokens, cx))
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
    let mut card = grouped_card(tokens);
    for (index, entry) in entries.iter().enumerate() {
        let removed = entry.clone();
        card = card
            .child(setting_row(
                app,
                sanitize_single_line(entry),
                None,
                option_pill((remove_id, index), "Remove", false, tokens).on_click(
                    cx.listener(move |app, _ev, _w, cx| app.remove_origin(list, &removed, cx)),
                ),
                tokens,
            ))
            .child(row_divider(tokens));
    }

    let field = text_field(app, input_id, input, "host or host:port", focus, tokens, cx);

    card.child(
        div()
            .px(px(11.0))
            .py_3()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(field))
            .child(
                aligned_field_button((add_id, 0), "Add", tokens)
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
            |path| app.state.shown_name(&sanitize_single_line(path)),
        );
    let mut selector = div().flex().flex_row().items_center().gap_1();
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

    let profile_summary = if app.state.workspace_root.is_empty() {
        "Manage workspace cookies, logins, and site data.".to_string()
    } else {
        match &settings.browser_info {
            None => "Checking workspace profile size…".to_string(),
            Some((_, None)) => "No profile data stored yet for this workspace.".to_string(),
            Some((_, Some(bytes))) => format!(
                "{} stored for this workspace. Clear cookies and logins there.",
                format_bytes(*bytes)
            ),
        }
    };

    let engine_card = grouped_card(tokens)
        .child(toggle_row(
            app,
            "br-enabled",
            "Browser tools",
            "Let agents open and operate web pages, behind the permission prompts.",
            "enabled",
            browser.enabled,
            tokens,
            cx,
        ))
        .child(row_divider(tokens))
        .child(setting_row(app, "Browser", Some(&chosen), selector, tokens))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Viewport",
            None,
            choice_group(
                "br-viewport",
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
            ),
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Browser window",
            None,
            choice_group(
                "br-headless",
                "headless",
                [
                    ("Headless", "true", browser.headless),
                    ("Visible", "false", !browser.headless),
                ],
                tokens,
                cx,
            ),
            tokens,
        ));

    let session_card = grouped_card(tokens)
        .child(toggle_row(
            app,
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
            app,
            "br-errors",
            "Attach page errors",
            "Add new console errors and failed requests to the agent's browser results.",
            "attach_errors",
            browser.attach_errors,
            tokens,
            cx,
        ))
        .child(row_divider(tokens))
        .child(
            div()
                .id("br-open-history")
                .tab_index(0)
                .focus(super::super::provider_login::focus_style(tokens))
                .cursor_pointer()
                .w_full()
                .px(px(11.0))
                .min_h(px(50.0))
                .py(px(if app.state.appearance.density.is_compact() {
                    6.0
                } else {
                    10.0
                }))
                .rounded(px(radius::ROW))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("History & Site Data"),
                        )
                        .child(
                            div()
                                .text_size(px(font_size::TRIGGER))
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(
                                    if !app.state.workspace_root.is_empty()
                                        && settings.browser_info.is_none()
                                    {
                                        super::super::Loading::inline(
                                            "Checking workspace profile size…",
                                            tokens,
                                            app.state.appearance.reduced_motion,
                                        )
                                        .key("settings-browser-size")
                                        .immediate_label()
                                        .into_any_element()
                                    } else {
                                        profile_summary.into_any_element()
                                    },
                                ),
                        ),
                )
                .child(lucide_icon(Icon::ChevronRight, 14.0, tokens.text_muted))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.select_settings_section(SettingsSection::History, cx);
                })),
        );

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Browsing",
            "The browser that agents use and that the Browser tab shows.",
            tokens,
        ))
        .child(group_label("Links & navigation", tokens))
        .child(browsing_card(app, tokens, cx))
        .child(group_label("Browser engine & viewport", tokens))
        .child(engine_card)
        .child(group_label("Session & diagnostics", tokens))
        .child(session_card)
        .child(group_label("Site rules", tokens))
        .child(
            super::search_row(app, "Allowed origins", tokens).child(
                div()
                    .px(px(16.0))
                    .text_size(px(font_size::TRIGGER))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Allowed origins"),
            ),
        )
        .child(origin_card(app, OriginList::Allowed, tokens, cx))
        .child(
            super::search_row(app, "Blocked origins", tokens).child(
                div()
                    .px(px(16.0))
                    .text_size(px(font_size::TRIGGER))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Blocked origins"),
            ),
        )
        .child(origin_card(app, OriginList::Blocked, tokens, cx))
        .child(
            div()
                .px(px(16.0))
                .pt_1()
                .flex()
                .flex_col()
                .gap_2()
                .child(note(
                    "Running JavaScript in a page asks first, also in Auto-Workspace mode and on local pages. Only YOLO mode skips the question, on pages that are already approved.",
                    tokens,
                ))
                .child(note(
                    "Turning the browser tools off or on, the two address lists and the browsing settings apply at once. The other settings apply at the next browser start.",
                    tokens,
                )),
        )
}
