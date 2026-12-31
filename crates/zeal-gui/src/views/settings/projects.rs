//! The Projects and Archived Chats pages, and what their buttons do.

use super::{empty_card_row, grouped_card, inline_search_bar, option_pill, row_divider};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, lucide_icon};
use crate::projects::{FolderStatus, ProjectRow, chosen_project_folder, probe_folder};
use crate::right_pane::{format_relative_time, normalize_workspace_key, session_activity_ts};
use crate::settings_model::{SettingsFocus, SettingsSection};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, text_tooltip};
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, PathPromptOptions, Styled, div, prelude::*, px,
};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use zeal_protocol::WorkspaceTrustState;

/// Longest title and location shown. GPUI does not put an ellipsis on text in these rows.
const MAX_TITLE_CHARS: usize = 48;
const MAX_LOCATION_CHARS: usize = 44;
/// The actions of a row go to a line of their own when less than this is left for its text.
const MIN_TEXT_WIDTH: f32 = 260.0;

/// Deterministic muted accent pairs `(bg_rgb, fg_dark, fg_light)` for project initial tiles.
const TILE_ACCENTS: [(u32, u32, u32); 6] = [
    (0x9482F0, 0xC8BDF9FF, 0x5B47B8FF), // lavender
    (0x4C8BF5, 0x9FC2FDFF, 0x1E56B5FF), // blue
    (0x4CC09D, 0x8DE0C4FF, 0x0F7A58FF), // teal
    (0xE0A243, 0xF2CE8CFF, 0x8E5E0AFF), // amber
    (0xE86A60, 0xF5AAA4FF, 0xB4362DFF), // coral
    (0xE8894F, 0xF5BC98FF, 0x9E4B18FF), // peach
];

fn is_dark_surface(color: u32) -> bool {
    let r = (color >> 24) & 0xFF;
    let g = (color >> 16) & 0xFF;
    let b = (color >> 8) & 0xFF;
    (r * 299 + g * 587 + b * 114) < 128_000
}

fn project_tile_colors(name: &str, tokens: &ThemeTokens) -> (u32, u32) {
    let hash = name.bytes().fold(2_166_136_261u32, |acc, byte| {
        (acc ^ u32::from(byte)).wrapping_mul(16_777_619)
    });
    let (rgb, fg_dark, fg_light) = TILE_ACCENTS[(hash as usize) % TILE_ACCENTS.len()];
    if is_dark_surface(tokens.surface_raised) {
        ((rgb << 8) | 0x33, fg_dark)
    } else {
        ((rgb << 8) | 0x24, fg_light)
    }
}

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
        if !self.try_close_settings() {
            cx.notify();
            return;
        }
        match session {
            Some(session_id) => self.switch_to_session(session_id, cx),
            None => self.create_new_session_in_workspace(root, cx),
        }
    }

    fn restore_and_open(&mut self, session_id: String, cx: &mut Context<Self>) {
        if !self.try_close_settings() {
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

fn page_header(
    title: &str,
    subtitle: &str,
    controls: impl IntoElement,
    tokens: &ThemeTokens,
) -> gpui::Div {
    div()
        .w_full()
        .px(px(16.0))
        .pb_1()
        .flex()
        .flex_wrap()
        .items_end()
        .justify_between()
        .gap_x_4()
        .gap_y_3()
        .child(
            div()
                .flex_1()
                .min_w(px(210.0))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(font_size::PAGE_TITLE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(subtitle.to_owned()),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .child(controls),
        )
}

fn list_row(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(radius::ROW))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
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

fn project_trust_status(row: &ProjectRow) -> (&'static str, bool) {
    match (row.folder, row.trust) {
        (Some(FolderStatus::Missing), _) => ("Folder not found", true),
        (Some(FolderStatus::DriveUnavailable), _) => ("Drive unavailable", true),
        (_, Some(WorkspaceTrustState::Trusted)) => ("Trusted", false),
        (_, Some(WorkspaceTrustState::Untrusted)) => ("Not trusted", true),
        (_, Some(WorkspaceTrustState::Changed)) => ("Changed since trusted", true),
        (_, Some(WorkspaceTrustState::Invalid)) => ("Invalid project config", true),
        (_, Some(WorkspaceTrustState::NotRequired)) => ("No trust needed", false),
        _ => ("Checking…", false),
    }
}

fn project_subtitle(
    app: &ZealGuiApp,
    idx: usize,
    row: &ProjectRow,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let full_path = app.state.shown_name(&sanitize_single_line(&row.root));
    let elided = elide_middle(&full_path, MAX_LOCATION_CHARS);
    let (trust_label, warns) = project_trust_status(row);
    let mut sessions = count(row.chats, "session");
    if row.archived > 0 {
        sessions.push_str(&format!(" · {} archived", row.archived));
    }

    div()
        .id(("project-location", idx))
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_1()
        .text_size(px(font_size::TRIGGER))
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(sessions)
        .child(format!("· {elided}"))
        .child(if trust_label == "Checking…" {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child("·")
                .child(
                    super::super::Loading::inline(
                        "Checking…",
                        tokens,
                        app.state.appearance.reduced_motion,
                    )
                    .key(format!("project-trust-{idx}"))
                    .immediate_label()
                    .text_size(font_size::CAPTION)
                    .color_secondary(tokens.text_secondary),
                )
                .into_any_element()
        } else {
            div()
                .when(warns, |el| {
                    el.text_color(ThemeTokens::color(tokens.warning))
                })
                .child(format!("· {trust_label}"))
                .into_any_element()
        })
        .tooltip(text_tooltip(full_path, tokens))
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

    let header_controls = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(184.0))
                .flex()
                .items_center()
                .child(inline_search_bar(
                    app,
                    "projects-search",
                    &app.state.projects_page.search,
                    "Find a project",
                    SettingsFocus::ProjectSearch,
                    tokens,
                    cx,
                )),
        )
        .child(
            div()
                .id(("project-add", 0usize))
                .tab_index(0)
                .focus(super::super::provider_login::focus_style(tokens))
                .active(|s| s.opacity(0.85))
                .cursor_pointer()
                .flex_shrink_0()
                .h(px(32.0))
                .px_3()
                .rounded(px(radius::CONTROL))
                .bg(ThemeTokens::color(tokens.surface_button_secondary))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
                .flex()
                .items_center()
                .gap_1p5()
                .whitespace_nowrap()
                .text_size(px(font_size::BUTTON))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(lucide_icon(Icon::Plus, 13.0, tokens.text_primary))
                .child("Add project…")
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.open_new_project_modal(cx);
                })),
        );

    let group_header = div()
        .px(px(16.0))
        .pt(px(12.0))
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_size(px(font_size::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("LOCAL WORKSPACES"),
        )
        .child(
            div()
                .px_1p5()
                .py(px(1.5))
                .rounded(px(radius::TRIGGER))
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .text_size(px(font_size::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("This device"),
        );

    let list = if rows.is_empty() {
        let (title, detail) = if query.is_empty() {
            (
                "No projects yet".to_string(),
                Some("Add a local folder to start organizing your chats.".to_string()),
            )
        } else {
            (
                "No matching projects".to_string(),
                Some(format!(
                    "No projects match “{}”.",
                    sanitize_single_line(query)
                )),
            )
        };
        grouped_card(tokens).w_auto().child(empty_card_row(
            Icon::Folder,
            title,
            detail.as_deref(),
            tokens,
        ))
    } else {
        // Stretched by the column: a percentage width is measured wrongly around wrapped rows.
        let mut list = grouped_card(tokens).w_auto();
        for (idx, row) in rows.iter().enumerate() {
            if idx > 0 {
                list = list.child(row_divider(tokens));
            }
            let name = app.state.shown_project(&row.root, &row.name);
            let (tile_bg, tile_fg) = project_tile_colors(&name, tokens);
            let initial = if app.state.privacy_mode() {
                'P'
            } else {
                row.initial
            };
            list = list.child(
                list_row(tokens)
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(30.0))
                            .rounded(px(radius::CONTROL))
                            .bg(ThemeTokens::color(tile_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(font_size::BASE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ThemeTokens::color(tile_fg))
                            .child(initial.to_string()),
                    )
                    .child(
                        div()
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
                                    .child(elide_end(&name, MAX_TITLE_CHARS)),
                            )
                            .child(project_subtitle(app, idx, row, tokens)),
                    )
                    .child(project_actions(idx, row, tokens, cx)),
            );
        }
        list
    };

    div()
        .flex()
        .flex_col()
        .gap_2p5()
        .child(page_header(
            "Projects",
            "Folders your chats work in. Adding or locating a folder does not trust it.",
            header_controls,
            tokens,
        ))
        .child(group_header)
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

    let header_controls = div()
        .w(px(210.0))
        .flex()
        .items_center()
        .child(inline_search_bar(
            app,
            "archived-search",
            &state.projects_page.archive_search,
            "Find an archived chat",
            SettingsFocus::ArchiveSearch,
            tokens,
            cx,
        ));

    let mut chips = div().px(px(16.0)).flex().flex_wrap().gap_1p5();
    let all = std::iter::once((None, "All projects".to_string()));
    let each = filters
        .iter()
        .map(|(key, label)| (Some(key.clone()), state.shown_project(key, label)));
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
        let (title, detail) = if !any_archived {
            (
                "No archived chats".to_string(),
                Some(
                    "Archive a chat from its menu in the sidebar to keep it out of view."
                        .to_string(),
                ),
            )
        } else if !query.is_empty() {
            (
                "No matching archived chats".to_string(),
                Some(format!(
                    "No archived chats match “{}”.",
                    sanitize_single_line(query)
                )),
            )
        } else {
            (
                "No archived chats in this project".to_string(),
                Some("Choose another project filter above to see archived chats.".to_string()),
            )
        };
        grouped_card(tokens).w_auto().child(empty_card_row(
            Icon::Archive,
            title,
            detail.as_deref(),
            tokens,
        ))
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
            let activity = format_relative_time(session_activity_ts(session), now);
            let restore_id = session.session_id.clone();
            let open_id = session.session_id.clone();

            let mut meta = div()
                .id(("archived-location", idx))
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x_1()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(app.state.shown_project(root, &project))
                .child(format!("· {activity}"));
            if !root.is_empty() {
                let full_path = app.state.shown_name(&sanitize_single_line(root));
                let elided = elide_middle(&full_path, MAX_LOCATION_CHARS);
                meta = meta
                    .child(format!("· {elided}"))
                    .tooltip(text_tooltip(full_path, tokens));
            }

            list = list.child(
                list_row(tokens)
                    .child(
                        div()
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
                                    .child(elide_end(
                                        &sanitize_single_line(&session.title),
                                        MAX_TITLE_CHARS,
                                    )),
                            )
                            .child(meta),
                    )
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
                                    "Restore & open",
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
        .child(page_header(
            "Archived Chats",
            "Chats you took out of the sidebar. Their history and files are kept.",
            header_controls,
            tokens,
        ))
        .when(any_archived, |page| page.child(chips))
        .child(list)
}
