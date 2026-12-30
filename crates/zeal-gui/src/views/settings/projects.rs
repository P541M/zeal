//! The Projects and Archived Chats pages, and what their buttons do.

use super::{grouped_card, option_pill, row_divider, section_heading};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::projects::{FolderStatus, ProjectRow, chosen_project_folder, probe_folder};
use crate::right_pane::{format_relative_time, normalize_workspace_key, session_activity_ts};
use crate::settings_model::{SettingsFocus, SettingsSection};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, PathPromptOptions, Styled, div, prelude::*, px,
};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use zeal_protocol::WorkspaceTrustState;

/// Longest title and location shown. GPUI does not put an ellipsis on text in these rows.
const MAX_TITLE_CHARS: usize = 48;
const MAX_LOCATION_CHARS: usize = 48;
/// The actions of a row go to a line of their own when less than this is left for its text.
const MIN_TEXT_WIDTH: f32 = 300.0;

impl ZealGuiApp {
    /// Looks for the project folders off the UI thread, then asks for their trust state.
    pub(crate) fn probe_projects(&mut self, cx: &mut Context<Self>) {
        for root in self.state.start_project_probes() {
            cx.spawn(async move |this, cx| {
                let path = PathBuf::from(&root);
                let status = cx
                    .background_executor()
                    .spawn(async move { probe_folder(&path) })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    if let Some(command) = app.state.apply_folder_status(&root, status) {
                        app.send(command);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Leaves Settings for the latest chat of a project, or for a new one.
    fn open_project(&mut self, root: String, session: Option<String>, cx: &mut Context<Self>) {
        if !self.state.request_close_settings() {
            cx.notify();
            return;
        }
        match session {
            Some(session_id) => self.switch_to_session(session_id, cx),
            None => self.create_new_session_in_workspace(root, cx),
        }
    }

    fn restore_and_open(&mut self, session_id: String, cx: &mut Context<Self>) {
        if !self.state.request_close_settings() {
            cx.notify();
            return;
        }
        self.archive_session(session_id.clone(), false, cx);
        self.switch_to_session(session_id, cx);
    }

    fn locate_project(&mut self, from: String, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Locate project folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                match chosen_project_folder(&path, Some(&app.reconnect_paths.state_dir)) {
                    Ok(to) => app.state.request_relocate_project(&from, &to),
                    Err(message) => {
                        app.state.settings.feedback_message = Some(message);
                        app.state.settings.feedback_is_error = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn elide_end(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some(_) => text.chars().take(max - 1).chain(['…']).collect(),
        None => text.to_string(),
    }
}

/// Shortens a path in the middle, so that both the drive and the folder stay readable.
fn elide_middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let head = max / 3;
    let tail = max - head - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

fn count(number: usize, one: &str) -> String {
    format!("{number} {one}{}", if number == 1 { "" } else { "s" })
}

fn search_field(
    app: &ZealGuiApp,
    id: &'static str,
    value: &str,
    placeholder: &'static str,
    focus: SettingsFocus,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let focused = app.state.settings.focus == focus;
    let caret = || caret_bar(app.caret_visible, 13.0, tokens);
    div()
        .id(id)
        .cursor_text()
        .flex_1()
        .min_w_0()
        .px_2p5()
        .py_1p5()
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
        .gap_1p5()
        .text_size(px(font_size::BASE))
        .child(lucide_icon(Icon::Search, 13.0, tokens.text_muted))
        .when(focused && value.is_empty(), |row| row.child(caret()))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(ThemeTokens::color(if value.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .child(if value.is_empty() {
                    placeholder.to_string()
                } else {
                    sanitize_single_line(value)
                }),
        )
        .when(focused && !value.is_empty(), |row| row.child(caret()))
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            app.state.settings.focus = focus;
            cx.notify();
        }))
}

fn empty_state(text: String, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .px_1()
        .py_4()
        .text_size(px(font_size::BASE))
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(text)
}

/// Name, location and a line of facts: the left side of a row.
fn row_text(
    id: (&'static str, usize),
    title: String,
    location: Option<String>,
    facts: gpui::Div,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let mut text = div()
        .flex_1()
        .flex_basis(px(MIN_TEXT_WIDTH))
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(px(font_size::BASE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(elide_end(&title, MAX_TITLE_CHARS)),
        );
    if let Some(location) = location {
        let full = location.clone();
        text = text.child(
            div()
                .id(id)
                .w_full()
                .truncate()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(elide_middle(&location, MAX_LOCATION_CHARS))
                .tooltip(text_tooltip(full, tokens)),
        );
    }
    text.child(facts)
}

fn list_row() -> gpui::Div {
    div()
        .px(px(14.0))
        .py(px(10.0))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_3()
}

/// The buttons of a row, on its right or, when wrapped, below on the right.
fn row_actions() -> gpui::Div {
    div()
        .flex_shrink_0()
        .ml_auto()
        .flex()
        .items_center()
        .gap_1p5()
}

fn facts_line(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x_1()
        .text_size(px(font_size::SECTION_HEADER))
        .text_color(ThemeTokens::color(tokens.text_secondary))
}

fn project_facts(row: &ProjectRow, tokens: &ThemeTokens) -> gpui::Div {
    let mut line = facts_line(tokens).child(count(row.chats, "chat"));
    if row.archived > 0 {
        line = line.child(format!("· {} archived", row.archived));
    }
    let (label, warns) = match (row.folder, row.trust) {
        (Some(FolderStatus::Missing), _) => ("Folder not found", true),
        (Some(FolderStatus::DriveUnavailable), _) => ("Drive unavailable", true),
        (_, Some(WorkspaceTrustState::Trusted)) => ("Trusted", false),
        (_, Some(WorkspaceTrustState::Untrusted)) => ("Not trusted", true),
        (_, Some(WorkspaceTrustState::Changed)) => ("Changed since trusted", true),
        (_, Some(WorkspaceTrustState::Invalid)) => ("Invalid project config", true),
        (_, Some(WorkspaceTrustState::NotRequired)) => ("No trust needed", false),
        _ => ("Checking…", false),
    };
    line.child(
        div()
            .when(warns, |el| {
                el.text_color(ThemeTokens::color(tokens.warning))
            })
            .child(format!("· {label}")),
    )
}

fn project_actions(
    idx: usize,
    row: &ProjectRow,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let mut actions = row_actions();
    let lost = matches!(
        row.folder,
        Some(FolderStatus::Missing | FolderStatus::DriveUnavailable)
    );
    let root = row.root.clone();
    if lost && row.chats + row.archived > 0 {
        actions = actions.child(
            option_pill(("project-locate", idx), "Locate…", false, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.locate_project(root.clone(), cx);
                },
            )),
        );
    } else {
        let ready = row.folder == Some(FolderStatus::Available);
        let session = row.open_session.clone();
        actions = actions.child(
            option_pill(("project-open", idx), "Open", false, tokens)
                .when(!ready, |el| el.opacity(0.5).cursor_default())
                .when(ready, |el| {
                    el.on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.open_project(root.clone(), session.clone(), cx);
                    }))
                }),
        );
    }
    if row.chats > 0 {
        let root = row.root.clone();
        actions = actions.child(
            option_pill(("project-hide", idx), "Remove from sidebar", false, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    app.state.request_hide_project(&root);
                    cx.notify();
                }),
            ),
        );
    } else if row.archived > 0 {
        let root = row.root.clone();
        actions = actions.child(
            option_pill(("project-archived", idx), "View archived", false, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    app.state.show_archived_of(&root);
                    app.select_settings_section(SettingsSection::ArchivedChats, cx);
                }),
            ),
        );
    }
    actions
}

pub(super) fn render_projects_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let rows = app.state.project_rows();
    let query = app.state.projects_page.search.trim();

    let toolbar = div()
        .flex()
        .items_center()
        .gap_2()
        .child(search_field(
            app,
            "projects-search",
            &app.state.projects_page.search,
            "Search by name or location…",
            SettingsFocus::ProjectSearch,
            tokens,
            cx,
        ))
        .child(
            option_pill(("project-add", 0), "Add project…", false, tokens).on_click(cx.listener(
                |app, _ev, _w, cx| {
                    app.open_new_project_modal(cx);
                },
            )),
        );

    let list = if rows.is_empty() {
        empty_state(
            if query.is_empty() {
                "No projects yet. Add a folder to start.".to_string()
            } else {
                format!("No projects match “{}”.", sanitize_single_line(query))
            },
            tokens,
        )
    } else {
        // Stretched by the column: a percentage width is measured wrongly around wrapped rows.
        let mut list = grouped_card(tokens).w_auto();
        for (idx, row) in rows.iter().enumerate() {
            if idx > 0 {
                list = list.child(row_divider(tokens));
            }
            list = list.child(
                list_row()
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(28.0))
                            .rounded(px(radius::CONTROL))
                            .bg(ThemeTokens::color(tokens.surface_subtle))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(font_size::BASE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(row.initial.to_string()),
                    )
                    .child(row_text(
                        ("project-location", idx),
                        row.name.clone(),
                        Some(sanitize_single_line(&row.root)),
                        project_facts(row, tokens),
                        tokens,
                    ))
                    .child(project_actions(idx, row, tokens, cx)),
            );
        }
        list
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Projects",
            "Folders your chats work in. Adding or locating a folder does not trust it.",
            tokens,
        ))
        .child(toolbar)
        .child(list)
}

pub(super) fn render_archived_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let state = &app.state;
    let rows = state.archived_rows();
    let filters = state.archived_project_filters();
    let selected = state.archive_filter();
    let query = state.projects_page.archive_search.trim();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);

    let mut chips = div().flex().flex_wrap().gap_1p5();
    let all = std::iter::once((None, "All projects".to_string()));
    let each = filters
        .iter()
        .map(|(key, label)| (Some(key.clone()), label.clone()));
    for (idx, (key, label)) in all.chain(each).enumerate() {
        let active = selected == key.as_deref();
        chips = chips.child(
            option_pill(("archive-filter", idx), &label, active, tokens)
                .when(!active, |el| {
                    el.text_color(ThemeTokens::color(tokens.text_secondary))
                })
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.projects_page.archive_filter.clone_from(&key);
                    cx.notify();
                })),
        );
    }

    let any_archived = state.sessions.iter().any(|s| s.archived);
    let list = if rows.is_empty() {
        empty_state(
            if !any_archived {
                "No archived chats. Archive a chat from its menu in the sidebar.".to_string()
            } else {
                format!("No archived chats match “{}”.", sanitize_single_line(query))
            },
            tokens,
        )
    } else {
        // Stretched by the column: a percentage width is measured wrongly around wrapped rows.
        let mut list = grouped_card(tokens).w_auto();
        for (idx, session) in rows.into_iter().enumerate() {
            if idx > 0 {
                list = list.child(row_divider(tokens));
            }
            let root = session.workspace_root.trim();
            // The label of the filter, which tells projects of the same name apart.
            let key = normalize_workspace_key(root);
            let project = filters
                .iter()
                .find(|(other, _)| *other == key)
                .map(|(_, label)| label.clone())
                .unwrap_or_default();
            let restore_id = session.session_id.clone();
            let open_id = session.session_id.clone();
            list = list.child(
                list_row()
                    .child(row_text(
                        ("archived-location", idx),
                        sanitize_single_line(&session.title),
                        (!root.is_empty()).then(|| sanitize_single_line(root)),
                        facts_line(tokens).child(project).child(format!(
                            "· {}",
                            format_relative_time(session_activity_ts(session), now)
                        )),
                        tokens,
                    ))
                    .child(
                        row_actions()
                            .child(
                                option_pill(("archived-restore", idx), "Restore", false, tokens)
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.archive_session(restore_id.clone(), false, cx);
                                    })),
                            )
                            .child(
                                option_pill(
                                    ("archived-open", idx),
                                    "Restore and open",
                                    false,
                                    tokens,
                                )
                                .on_click(cx.listener(
                                    move |app, _ev, _w, cx| {
                                        app.restore_and_open(open_id.clone(), cx);
                                    },
                                )),
                            ),
                    ),
            );
        }
        list
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Archived Chats",
            "Chats you took out of the sidebar. Their history and files are kept.",
            tokens,
        ))
        .child(div().flex().child(search_field(
            app,
            "archived-search",
            &state.projects_page.archive_search,
            "Search archived chats…",
            SettingsFocus::ArchiveSearch,
            tokens,
            cx,
        )))
        .when(any_archived, |page| page.child(chips))
        .child(list)
}
