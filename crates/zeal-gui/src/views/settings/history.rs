//! History & Site Data settings section: the workspace browser profile and the opt-in
//! local browsing history. They are separate, and each deletion needs a second click.

use super::{
    danger_pill, empty_card_row, group_label, grouped_card, inline_search_bar, option_pill,
    row_divider, section_heading, segment_pill, segmented_group, setting_row, toggle_switch,
};
use crate::actions::sanitize_single_line;
use crate::icons::Icon;
use crate::right_pane::format_relative_time;
use crate::settings_model::{HistoryDeletion, RETENTION_CHOICES, SettingsFocus, format_bytes};
use crate::theme::{ThemeTokens, font_size};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use std::path::Path;

fn elide_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    let head = max_chars / 3;
    let tail = max_chars - head - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

/// A button for a deletion; filled once the next click runs it.
fn delete_pill(
    id: (&'static str, usize),
    label: &str,
    armed: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let label = if armed { "Confirm delete" } else { label };
    danger_pill(id, label, tokens).when(armed, |btn| {
        btn.bg(ThemeTokens::color(tokens.danger))
            .text_color(ThemeTokens::color(0xF6F7F9FF))
            .font_weight(FontWeight::SEMIBOLD)
    })
}

impl ZealGuiApp {
    pub(crate) fn search_history(&mut self, cx: &mut Context<Self>) {
        let workspace = self.state.workspace_root.clone();
        if !workspace.is_empty() {
            let command = self.state.settings.build_history_command(&workspace);
            self.send(command);
        }
        cx.notify();
    }

    fn delete_history(&mut self, deletion: HistoryDeletion, cx: &mut Context<Self>) {
        let workspace = self.state.workspace_root.clone();
        let commands = match deletion {
            HistoryDeletion::Retention(days) => {
                self.state.settings.select_retention(&workspace, days)
            }
            deletion => self
                .state
                .settings
                .click_delete_history(&workspace, deletion),
        };
        if !self.send_commands(commands) {
            self.state.settings.saving_config = false;
            self.state.settings.feedback_message =
                Some("Nothing was deleted: the daemon is not connected.".to_string());
            self.state.settings.feedback_is_error = true;
        }
        cx.notify();
    }
}

fn history_card(app: &ZealGuiApp, tokens: &ThemeTokens, cx: &mut Context<ZealGuiApp>) -> gpui::Div {
    let settings = &app.state.settings;
    let workspace = app.state.workspace_root.as_str();
    let browser = &settings.parsed_config.browser;
    let saving = browser.save_history;

    let toggle = toggle_switch(("br-save-history", 0), saving, tokens).on_click(cx.listener(
        move |app, _ev, _w, cx| {
            let next = if saving { "false" } else { "true" };
            app.set_config_value("browser", "save_history", next, cx);
        },
    ));
    let days = browser.history_retention_days;
    let mut retention = segmented_group(tokens);
    let mut armed_retention = false;
    for (index, choice) in RETENTION_CHOICES.into_iter().enumerate() {
        let armed = settings.history_armed(workspace, HistoryDeletion::Retention(choice));
        armed_retention |= armed;
        let label = if armed {
            format!("Confirm {choice}d")
        } else {
            format!("{choice}d")
        };
        retention = retention.child(
            segment_pill(("br-retention", index), &label, days == choice, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    app.delete_history(HistoryDeletion::Retention(choice), cx);
                }),
            ),
        );
    }
    let retention_desc = if armed_retention {
        "Click again to shorten it. Older entries of every workspace are permanently deleted."
            .to_string()
    } else {
        format!("Entries older than {days} days are deleted.")
    };

    let card = grouped_card(tokens)
        .child(setting_row(
            app,
            "Save local browsing history",
            Some(
                "Off by default. Keeps the site and page title of pages loaded in Zeal's \
                 browser, never paths or query strings, on this computer. Temporary profiles \
                 are not recorded and your personal browser's history is never read.",
            ),
            toggle,
            tokens,
        ))
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Retention",
            Some(&retention_desc),
            retention,
            tokens,
        ));

    if workspace.is_empty() {
        return card.child(row_divider(tokens)).child(empty_card_row(
            Icon::Clock,
            "No workspace open",
            Some("History is kept per workspace."),
            tokens,
        ));
    }

    let entries = settings
        .browser_history
        .as_ref()
        .filter(|(root, _)| root == workspace)
        .map(|(_, entries)| entries.as_slice());
    let searching = !settings.history_query.trim().is_empty();
    let clear_armed = settings.history_armed(workspace, HistoryDeletion::All);
    // Nothing to clear once the whole list is known to be empty.
    let empty = !searching && entries.is_some_and(<[_]>::is_empty);
    let mut card = card;
    if !empty {
        card = card.child(row_divider(tokens)).child(setting_row(
            app,
            "Clear history",
            Some(if clear_armed {
                "Click again to permanently delete this workspace's history."
            } else {
                "Deletes this workspace's history only. Cookies and sign-ins stay."
            }),
            delete_pill(
                ("br-history-clear", 0),
                "Clear history",
                clear_armed,
                tokens,
            )
            .on_click(cx.listener(|app, _ev, _w, cx| app.delete_history(HistoryDeletion::All, cx))),
            tokens,
        ));
    }
    let mut card = card.child(row_divider(tokens)).child(
        div()
            .w_full()
            .px(px(10.0))
            .py(px(8.0))
            .flex()
            .child(inline_search_bar(
                app,
                "history-search-input",
                &settings.history_query,
                "Search by title or host (press Enter)…",
                SettingsFocus::HistorySearch,
                tokens,
                cx,
            )),
    );

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        });
    match entries {
        None => card.child(
            div()
                .w_full()
                .px_4()
                .py_6()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    super::super::Loading::inline(
                        "Loading…",
                        tokens,
                        app.state.appearance.reduced_motion,
                    )
                    .key("settings-history-entries"),
                ),
        ),
        Some([]) if searching => card.child(empty_card_row(
            Icon::Search,
            "No matching entries",
            None,
            tokens,
        )),
        Some([]) => card.child(empty_card_row(
            Icon::Clock,
            "No browsing history",
            Some(if saving {
                "Pages you load from now on appear here."
            } else {
                "Turn on saving to record pages."
            }),
            tokens,
        )),
        Some(entries) => {
            for entry in entries {
                let id = entry.id;
                let index = usize::try_from(id).unwrap_or_default();
                let origin = app
                    .state
                    .shown_name(&sanitize_single_line(entry.origin.expose()));
                let title = sanitize_single_line(entry.title.expose());
                let age = match format_relative_time(entry.visited_at, now).as_str() {
                    "now" => "just now".to_string(),
                    age => format!("{age} ago"),
                };
                let (title, detail) = if title.is_empty() {
                    (origin, age)
                } else {
                    (app.state.shown_name(&title), format!("{origin} · {age}"))
                };
                let armed = settings.history_armed(workspace, HistoryDeletion::Entry(id));
                card = card.child(row_divider(tokens)).child(
                    div()
                        .w_full()
                        .px(px(11.0))
                        .py(px(7.0))
                        .flex()
                        .items_center()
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
                                        .truncate()
                                        .text_size(px(font_size::BASE))
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(elide_middle(&title, 44)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(font_size::TRIGGER))
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(elide_middle(&detail, 52)),
                                ),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                if armed {
                                    delete_pill(
                                        ("br-history-delete", index),
                                        "Delete",
                                        true,
                                        tokens,
                                    )
                                } else {
                                    option_pill(
                                        ("br-history-delete", index),
                                        "Delete",
                                        false,
                                        tokens,
                                    )
                                }
                                .on_click(cx.listener(
                                    move |app, _ev, _w, cx| {
                                        app.delete_history(HistoryDeletion::Entry(id), cx);
                                    },
                                )),
                            ),
                        ),
                );
            }
            card
        }
    }
}

pub(super) fn render_history_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let workspace = app.state.workspace_root.as_str();

    let profile_card = if workspace.is_empty() {
        grouped_card(tokens).child(empty_card_row(
            Icon::Globe,
            "No workspace open",
            Some("Open a workspace to inspect or clear its browser profile."),
            tokens,
        ))
    } else {
        let workspace_name = Path::new(workspace)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(sanitize_single_line)
            .unwrap_or_else(|| sanitize_single_line(workspace));
        let workspace_name = app.state.shown_project(workspace, &workspace_name);
        let workspace_path = app.state.shown_name(&sanitize_single_line(workspace));

        let size_label = match &settings.browser_info {
            None => "Loading…".to_string(),
            Some((_, None)) => "No profile data stored yet".to_string(),
            Some((_, Some(bytes))) => format_bytes(*bytes),
        };
        let armed = settings.clear_profile_armed(workspace);
        let clear_label = if armed {
            "Confirm delete"
        } else {
            "Clear profile"
        };
        let clear_desc = if armed {
            "Click again to permanently delete cookies, site data, cache, and signed-in sessions for this workspace."
        } else {
            "Removes cookies, site data, cache, and signed-in sessions for this workspace. The history list below is kept. Close the browser first."
        };
        let clear_btn = danger_pill(("br-clear", 0), clear_label, tokens)
            .when(armed, |btn| {
                btn.bg(ThemeTokens::color(tokens.danger))
                    .text_color(ThemeTokens::color(0xF6F7F9FF))
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .on_click(cx.listener(|app, _ev, _w, cx| app.click_clear_profile(cx)));

        let kind = if settings.parsed_config.browser.ephemeral_profile {
            "Temporary profiles are on: new browsers keep no cookies or sign-ins. This clears the stored one."
        } else {
            "This workspace's browser keeps its cookies and sign-ins in its own profile."
        };

        grouped_card(tokens)
            .child(
                super::search_row(app, "Workspace browser profile", tokens)
                    .w_full()
                    .px(px(11.0))
                    .min_h(px(50.0))
                    .py(px(if app.state.appearance.density.is_compact() {
                        6.0
                    } else {
                        10.0
                    }))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_size(px(font_size::BASE))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child("Workspace browser profile"),
                            )
                            .child(if settings.browser_info.is_none() {
                                div()
                                    .flex_shrink_0()
                                    .child(
                                        super::super::Loading::inline(
                                            "Loading…",
                                            tokens,
                                            app.state.appearance.reduced_motion,
                                        )
                                        .key("settings-history-size")
                                        .immediate_label(),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .flex_shrink_0()
                                    .font_family(MONO_FONT)
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(size_label)
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .id(("history-ws-path", 0usize))
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(MONO_FONT)
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(elide_middle(
                                &format!("{workspace_name} · {workspace_path}"),
                                72,
                            ))
                            .tooltip(crate::views::text_tooltip(workspace_path, tokens)),
                    )
                    .child(
                        div()
                            .text_size(px(font_size::TRIGGER))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(kind),
                    ),
            )
            .child(row_divider(tokens))
            .child(setting_row(
                app,
                "Clear browser profile",
                Some(clear_desc),
                clear_btn,
                tokens,
            ))
    };

    let history_card = history_card(app, tokens, cx);

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "History & Site Data",
            "Workspace-scoped browser profile data and local browsing history.",
            tokens,
        ))
        .child(group_label("Workspace browser profile", tokens))
        .child(profile_card)
        .child(
            super::search_row(app, "Browsing history", tokens)
                .child(group_label("Browsing history", tokens)),
        )
        .child(history_card)
}
