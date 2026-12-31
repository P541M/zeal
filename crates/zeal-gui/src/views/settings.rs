//! Full GPUI Settings workspace (`Ctrl/Cmd+,`) with grouped navigation,
//! live Appearance controls, masked Keychain API key entry, Skills Hub (`SKILL.md`
//! viewer/editor + New Skill wizard), Audit Log, Memory Browser, Usage export,
//! Data & Storage cleanup, and comment-preserving raw `config.toml` editor.

mod about;
mod agent_behavior;
mod browser;
mod context_memory;
mod data_storage;
mod files_diffs;
mod general;
mod git;
mod github;
mod history;
mod hooks;
mod keybindings;
mod mcp;
mod permissions;
mod plugins;
mod privacy;
mod projects;
mod provider_availability;
mod providers;
mod skills;
mod terminal;
mod usage;

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::fonts::{MonoFontPreset, UiFontPreset};
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::{
    NAV_LABEL_FONT_SIZE, SettingsFocus, SettingsSection, editor_lines, nav_rail_width, step_value,
};
use crate::theme::{
    SurfaceStyle, ThemePreference, ThemePreset, ThemeTokens, UiDensity, font_size, parse_hex_rgb,
    radius,
};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar, profile};
use gpui::{
    Animation, AnimationExt, Context, FontWeight, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement, Styled, anchored, canvas, deferred, div, point, prelude::*, px,
    relative,
};
use zeal_protocol::ClientCommand;

const ACCENT_PRESETS: [(&str, &str, u32); 6] = [
    ("Lavender", "", 0x9482F0FF),
    ("Teal", "#4cc09d", 0x4CC09DFF),
    ("Blue", "#4c8bf5", 0x4C8BF5FF),
    ("Amber", "#e0a243", 0xE0A243FF),
    ("Coral", "#e86a60", 0xE86A60FF),
    ("Peach", "#e8894f", 0xE8894FFF),
];

fn section_icon(section: SettingsSection) -> Icon {
    match section {
        SettingsSection::FilesDiffs => Icon::FileDiff,
        SettingsSection::Terminal => Icon::Terminal,
        SettingsSection::History => Icon::Clock,
        SettingsSection::Privacy => Icon::Lock,
        SettingsSection::About => Icon::Info,
        SettingsSection::GitHub => Icon::GitBranch,
        SettingsSection::Profile => Icon::Activity,
        SettingsSection::General => Icon::SlidersHorizontal,
        SettingsSection::Appearance => Icon::Palette,
        SettingsSection::Notifications => Icon::Bell,
        SettingsSection::Models => Icon::KeyRound,
        SettingsSection::Agents => Icon::Bot,
        SettingsSection::SkillsHub => Icon::Sparkles,
        SettingsSection::Plugins => Icon::Puzzle,
        SettingsSection::McpServers => Icon::Plug,
        SettingsSection::Permissions => Icon::ShieldCheck,
        SettingsSection::Hooks => Icon::Webhook,
        SettingsSection::ContextMemory => Icon::Brain,
        SettingsSection::BrowserPreview => Icon::Globe,
        SettingsSection::Usage => Icon::ChartColumn,
        SettingsSection::Keybindings => Icon::Keyboard,
        SettingsSection::GitWorktrees => Icon::GitBranch,
        SettingsSection::DataStorage => Icon::HardDrive,
        SettingsSection::Projects => Icon::Folder,
        SettingsSection::ArchivedChats => Icon::Archive,
    }
}

pub(crate) fn render_settings_workspace(
    width: f32,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let compact = app.state.appearance.density.is_compact();
    let ui_font_family = app.state.appearance.ui_font_family();

    let search_query = &settings.section_search;
    let search_focused = settings.focus == SettingsFocus::SectionSearch;
    let search_trimmed = search_query.trim();
    let matches = SettingsSection::results(search_query);
    let show_raw_match = settings.raw_match();

    let any_saving = settings.saving_config
        || settings.saving_skill
        || settings.saving_api_key
        || settings.cleaning_worktrees;

    let nav_icon = |icon: Icon, color: u32| {
        div()
            .w(px(16.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(icon, 15.0, color))
    };

    let nav_row_pad_y = if compact { 3.5 } else { 5.0 };
    let nav_row_min_h = if compact { 28.0 } else { 30.0 };

    let search_box = div()
        .id("settings-section-search")
        .h(px(32.))
        .cursor_text()
        .mx_2()
        .mb_2()
        .flex_shrink_0()
        .px_2p5()
        .py_1p5()
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(if search_focused {
            tokens.border_focus
        } else {
            tokens.border_hairline
        }))
        .bg(ThemeTokens::color(tokens.surface_input_subtle))
        .flex()
        .items_center()
        .gap_1p5()
        .text_xs()
        .text_color(ThemeTokens::color(if search_query.is_empty() {
            tokens.text_muted
        } else {
            tokens.text_primary
        }))
        .child(lucide_icon(Icon::Search, 13.0, tokens.text_muted))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .when(search_focused && search_query.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(if search_query.is_empty() {
                            "Search settings…".to_string()
                        } else {
                            sanitize_single_line(search_query)
                        }),
                )
                .when(search_focused && !search_query.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                }),
        )
        .when(
            !search_focused && search_query.is_empty() && width >= 1050.,
            |row| {
                row.child(keycap(
                    if cfg!(target_os = "macos") {
                        "⌘+F"
                    } else {
                        "Ctrl+F"
                    },
                    tokens,
                ))
            },
        )
        .when(!search_query.is_empty(), |row| {
            row.child(
                div()
                    .id("settings-search-clear")
                    .cursor_pointer()
                    .p_0p5()
                    .rounded_full()
                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.state.settings.section_search.clear();
                        app.state.settings.search_index = app.state.settings.section.index();
                        app.settings_nav_position = None;
                        cx.notify();
                    })),
            )
        })
        .on_click(cx.listener(|app, _ev, _w, cx| {
            if app.state.settings.section_search.is_empty() {
                app.state.settings.search_index = app.state.settings.section.index();
            }
            app.state.settings.focus = SettingsFocus::SectionSearch;
            cx.notify();
        }));

    let mut rail_list = div()
        .id("settings-nav-rail")
        .track_scroll(&app.settings_nav)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_2()
        .pb_2()
        .flex()
        .flex_col()
        .gap_0p5();

    let searching = !search_trimmed.is_empty();
    let mut last_group = None;
    for (idx, &(page, target)) in matches.iter().enumerate() {
        if !searching && last_group != Some(page.group()) {
            last_group = Some(page.group());
            rail_list = rail_list.child(
                div()
                    .px_2p5()
                    .pt(px(if idx == 0 {
                        4.0
                    } else if compact {
                        10.0
                    } else {
                        14.0
                    }))
                    .pb(px(if compact { 2.0 } else { 4.0 }))
                    .flex_shrink_0()
                    .text_size(px(font_size::CAPTION))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(page.group().label()),
            );
        }
        let selected = if searching || search_focused {
            settings.search_index == idx
        } else {
            !settings.raw_editor_open && settings.section == page
        };
        rail_list = rail_list.child(
            div()
                .id(("settings-nav", idx))
                .cursor_pointer()
                .flex_shrink_0()
                .min_h(px(nav_row_min_h))
                .px_2p5()
                .py(px(nav_row_pad_y))
                .rounded(px(radius::ROW))
                .flex()
                .items_center()
                .gap_2()
                .when_some(ui_font_family, |el, family| el.font_family(family))
                .when(selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
                .text_color(ThemeTokens::color(if selected {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .child(nav_icon(
                    section_icon(page),
                    if selected {
                        tokens.text_primary
                    } else {
                        tokens.text_muted
                    },
                ))
                .child(if let Some(target_label) = target {
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(px(NAV_LABEL_FONT_SIZE))
                                .line_height(px(19.0))
                                .child(target_label),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(page.label()),
                        )
                        .into_any_element()
                } else {
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(NAV_LABEL_FONT_SIZE))
                        .line_height(px(19.0))
                        .child(page.label())
                        .into_any_element()
                })
                .on_click(
                    cx.listener(move |app, _, _, cx| app.navigate_settings(page, target, cx)),
                ),
        );
    }

    if show_raw_match {
        let selected = settings.search_index == matches.len();
        rail_list = rail_list.child(
            div()
                .id("settings-nav-raw-match")
                .cursor_pointer()
                .flex_shrink_0()
                .min_h(px(nav_row_min_h))
                .px_2p5()
                .py(px(nav_row_pad_y))
                .rounded(px(radius::ROW))
                .flex()
                .items_center()
                .gap_2()
                .when_some(ui_font_family, |el, family| el.font_family(family))
                .text_size(px(NAV_LABEL_FONT_SIZE))
                .line_height(px(19.0))
                .when(selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
                .text_color(ThemeTokens::color(if selected {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .child(nav_icon(
                    Icon::FileText,
                    if selected {
                        tokens.text_primary
                    } else {
                        tokens.text_muted
                    },
                ))
                .child(div().min_w_0().truncate().child("Raw config.toml"))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.open_settings_raw();
                    cx.notify();
                })),
        );
    }

    if matches.is_empty() && !show_raw_match {
        rail_list = rail_list.child(
            div()
                .px_2p5()
                .py_3()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No matching settings"),
        );
    }

    let rail = div()
        .w(px(nav_rail_width(width)))
        .flex_shrink_0()
        .min_h_0()
        .overflow_hidden()
        .pt_2()
        .pb_3()
        .bg(ThemeTokens::color(tokens.surface_chrome))
        .flex()
        .flex_col()
        .child(search_box)
        .when(!app.state.pending_approvals.is_empty(), |el| {
            el.child(
                div()
                    .id("settings-review")
                    .flex_shrink_0()
                    .mx_2()
                    .mb_2()
                    .p_2()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_raised))
                    .text_sm()
                    .text_color(ThemeTokens::color(tokens.accent_text))
                    .cursor_pointer()
                    .child("Review permission request")
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.state.open_permission_review();
                        cx.notify();
                    })),
            )
        })
        .child(rail_list)
        .when(any_saving, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .px_4()
                    .py_1()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("Saving…"),
            )
        })
        .child(
            div()
                .flex_shrink_0()
                .px_2()
                .pt_2()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .child(
                    div()
                        .id("toggle-raw-toml-btn")
                        .cursor_pointer()
                        .min_h(px(nav_row_min_h))
                        .px_2p5()
                        .py(px(nav_row_pad_y))
                        .rounded(px(radius::ROW))
                        .when_some(ui_font_family, |el, family| el.font_family(family))
                        .when(settings.raw_editor_open, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_active_item))
                        })
                        .when(!settings.raw_editor_open, |el| {
                            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        })
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(NAV_LABEL_FONT_SIZE))
                        .line_height(px(19.0))
                        .font_weight(if settings.raw_editor_open {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(ThemeTokens::color(if settings.raw_editor_open {
                            tokens.text_primary
                        } else {
                            tokens.text_secondary
                        }))
                        .child(nav_icon(
                            Icon::FileText,
                            if settings.raw_editor_open {
                                tokens.text_primary
                            } else {
                                tokens.text_muted
                            },
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(if settings.raw_editor_open {
                                    "Back to Controls"
                                } else {
                                    "Raw config.toml"
                                }),
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            if app.state.settings.raw_editor_open {
                                app.state.settings.raw_editor_open = false;
                                app.state.settings.focus = SettingsFocus::None;
                                app.settings_nav_position = None;
                            } else {
                                app.open_settings_raw();
                            }
                            cx.notify();
                        })),
                ),
        );

    let body_content = if settings.raw_editor_open {
        render_raw_toml_editor(app, tokens, cx).into_any_element()
    } else {
        match settings.section {
            SettingsSection::GitHub => {
                github::render_github_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::About => {
                about::render_about_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::History => {
                history::render_history_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::FilesDiffs => {
                files_diffs::render_files_diffs_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Terminal => {
                terminal::render_terminal_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Privacy => {
                privacy::render_privacy_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Profile => {
                profile::render_profile_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::General => {
                general::render_general_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Appearance => {
                render_appearance_section(app, width, tokens, cx).into_any_element()
            }
            SettingsSection::Notifications => {
                render_notifications_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Models => {
                providers::render_providers_section(app, width, tokens, cx).into_any_element()
            }
            SettingsSection::Agents => {
                agent_behavior::render_agent_behavior_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::SkillsHub => {
                skills::render_skills_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Plugins => {
                plugins::render_plugins_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::McpServers => {
                mcp::render_mcp_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Permissions => {
                permissions::render_permissions_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Hooks => {
                hooks::render_hooks_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::ContextMemory => {
                context_memory::render_context_memory_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::BrowserPreview => {
                browser::render_browser_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Usage => {
                usage::render_usage_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Keybindings => {
                keybindings::render_keybindings_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::GitWorktrees => {
                git::render_git_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::DataStorage => {
                data_storage::render_data_storage_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Projects => {
                projects::render_projects_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::ArchivedChats => {
                projects::render_archived_section(app, tokens, cx).into_any_element()
            }
        }
    };

    let dur = popup_duration(app.state.appearance.reduced_motion);

    div()
        .id("settings-workspace")
        .relative()
        .size_full()
        .flex()
        .overflow_hidden()
        .on_click(cx.listener(|app, _ev, _w, cx| {
            cx.stop_propagation();
            if app.dismiss_settings_menus() {
                cx.notify();
            }
        }))
        .on_mouse_move(cx.listener(|app, ev: &MouseMoveEvent, _w, cx| {
            if app.opacity_dragging {
                if !ev.dragging() {
                    app.finish_opacity_drag(cx);
                } else {
                    app.update_opacity_drag(ev.position.x, cx);
                }
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|app, _ev, _w, cx| {
                if app.opacity_dragging {
                    app.finish_opacity_drag(cx);
                }
            }),
        )
        .child(rail)
        // Right content pane: subtle tonal separation, zero harsh divider lines
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .bg(ThemeTokens::color(tokens.surface_canvas))
                .flex()
                .flex_col()
                // Restart-required banner
                .when(!settings.restart_required.is_empty(), |el| {
                    let keys = sanitize_single_line(&settings.restart_required.join(", "));
                    el.child(
                        div()
                            .mx_6()
                            .mt_4()
                            .rounded(px(radius::CONTROL))
                            .px_3()
                            .py_1p5()
                            .bg(ThemeTokens::color(tokens.surface_raised))
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child(format!("Takes effect after restarting Zeal: {keys}")),
                    )
                })
                .when_some(settings.config_problem.as_deref(), |el, problem| {
                    el.child(
                        div()
                            .mx_6()
                            .mt_4()
                            .rounded(px(radius::CONTROL))
                            .px_3()
                            .py_1p5()
                            .bg(ThemeTokens::color(tokens.surface_raised))
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child(
                                app.state.shown(&format!(
                                    "config.toml: {}",
                                    sanitize_single_line(problem)
                                )),
                            ),
                    )
                })
                // Feedback banner
                .when_some(settings.feedback_message.clone(), |el, msg| {
                    let msg = app.state.shown(&msg);
                    let is_err = settings.feedback_is_error;
                    el.child(
                        div()
                            .mx_6()
                            .mt_4()
                            .rounded(px(radius::CONTROL))
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_1p5()
                            .bg(ThemeTokens::color(tokens.surface_raised))
                            .text_xs()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(ThemeTokens::color(if is_err {
                                        tokens.danger
                                    } else {
                                        tokens.accent_text
                                    }))
                                    .child(sanitize_single_line(&msg)),
                            )
                            .child(
                                div()
                                    .id("dismiss-settings-feedback")
                                    .cursor_pointer()
                                    .px_1p5()
                                    .flex()
                                    .items_center()
                                    .child(lucide_icon(Icon::X, 13.0, tokens.text_muted))
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.feedback_message = None;
                                        app.state.settings.feedback_is_error = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                })
                .child(
                    div()
                        .id("settings-content-scroll")
                        .track_scroll(app.page_scroll())
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px(px(if width < 900. { 16. } else { 36. }))
                        .pt(px(20.0))
                        .pb(px(36.0))
                        .child(
                            div()
                                .w_full()
                                .max_w(px(640.0))
                                .mx_auto()
                                .child(body_content),
                        ),
                ),
        )
        .with_animation(
            "settings-enter",
            Animation::new(dur).with_easing(ease_out_cubic),
            |el, delta| el.opacity(delta),
        )
}

pub(super) fn section_heading(
    title: &str,
    subtitle: &str,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    div()
        .px(px(16.))
        .flex()
        .flex_col()
        .gap_1()
        .pb_1()
        .child(
            div()
                .text_size(px(font_size::PAGE_TITLE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(title.to_owned()),
        )
        .when(!subtitle.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(font_size::BASE))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(subtitle.to_owned()),
            )
        })
}

pub(super) fn group_label(title: &str, tokens: &ThemeTokens) -> impl IntoElement {
    div()
        .px(px(16.))
        .pt(px(18.))
        .text_size(px(font_size::SECTION_HEADER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(title.to_owned())
}

pub(super) fn grouped_card(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w_full()
        .p(px(4.))
        .rounded(px(radius::CARD))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .flex()
        .flex_col()
}

pub(super) fn row_divider(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .h(px(1.))
        .flex_shrink_0()
        .bg(ThemeTokens::color(tokens.border_hairline))
}

pub(super) fn keycap(label: &str, tokens: &ThemeTokens) -> gpui::Div {
    let mut keys = div().flex().items_center().justify_end().gap_1();
    for (index, chord) in label.split(" / ").enumerate() {
        if index > 0 {
            keys = keys.child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("/"),
            );
        }
        for part in chord.split('+') {
            keys = keys.child(
                div()
                    .whitespace_nowrap()
                    .min_w(px(22.))
                    .px_1p5()
                    .py_0p5()
                    .text_center()
                    .text_size(px(font_size::TRIGGER))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_subtle))
                    .rounded(px(5.))
                    .child(part.to_owned()),
            );
        }
    }
    keys
}

fn search_row(app: &ZealGuiApp, title: &str, tokens: &ThemeTokens) -> gpui::Div {
    match &app.settings_target {
        Some((label, anchor)) if *label == title => div()
            .relative()
            .child(
                div()
                    .id("settings-match")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .anchor_scroll(Some(anchor.clone())),
            )
            .rounded(px(radius::ROW))
            .bg(ThemeTokens::color(tokens.accent_soft)),
        _ => div(),
    }
}

/// Standard horizontal setting row inside a [`grouped_card`]: title + optional
/// muted description on the left, right-aligned control on the right.
pub(super) fn setting_row(
    app: &ZealGuiApp,
    title: impl Into<String>,
    description: Option<&str>,
    control: impl IntoElement,
    tokens: &ThemeTokens,
) -> gpui::Div {
    let title = title.into();
    let row = search_row(app, &title, tokens);
    let mut left = div()
        .flex_1()
        .min_w(px(174.))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(font_size::BASE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(title),
        );
    if let Some(desc) = description {
        left = left.child(
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(desc.to_string()),
        );
    }
    row.w_full()
        .px(px(11.0))
        .min_h(px(50.))
        .py(px(if app.state.appearance.density.is_compact() {
            6.
        } else {
            10.
        }))
        .rounded(px(radius::ROW))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x_3()
        .gap_y_2()
        .child(left)
        .child(div().flex_shrink_0().max_w_full().child(control))
}

pub(crate) fn segmented_group(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .max_w_full()
        .p(px(2.0))
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .items_center()
        .gap(px(2.0))
}

pub(crate) fn segment_pill(
    id: (&'static str, usize),
    label: &str,
    active: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .active(|s| s.opacity(0.8))
        .cursor_pointer()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2()
        .py(px(3.))
        .rounded(px(radius::TRIGGER))
        .text_size(px(font_size::TRIGGER))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .when(active, |el| {
            el.bg(ThemeTokens::color(tokens.surface_active_item))
        })
        .when(!active, |el| {
            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_raised)))
        })
        .text_color(ThemeTokens::color(if active {
            tokens.text_primary
        } else {
            tokens.text_secondary
        }))
        .child(label.to_string())
}

/// Unified compact `- | value | +` stepper pill with internal 1px hairline dividers.
pub(super) fn stepper_pill(
    value: impl Into<String>,
    minus: impl IntoElement,
    plus: impl IntoElement,
    tokens: &ThemeTokens,
) -> gpui::Div {
    div()
        .flex_shrink_0()
        .h(px(28.0))
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .overflow_hidden()
        .flex()
        .items_center()
        .child(minus)
        .child(
            div()
                .w(px(1.0))
                .h_full()
                .bg(ThemeTokens::color(tokens.border_hairline)),
        )
        .child(
            div()
                .px_2p5()
                .text_size(px(font_size::TRIGGER))
                .font_family(MONO_FONT)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(value.into()),
        )
        .child(
            div()
                .w(px(1.0))
                .h_full()
                .bg(ThemeTokens::color(tokens.border_hairline)),
        )
        .child(plus)
}

pub(super) fn icon_pill(
    id: (&'static str, usize),
    icon: Icon,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .active(|s| s.opacity(0.8))
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(26.0))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
        .child(lucide_icon(icon, 12.5, tokens.text_secondary))
}

pub(super) fn option_pill(
    id: (&'static str, usize),
    label: &str,
    active: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .active(|s| s.opacity(0.8))
        .cursor_pointer()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .text_size(px(font_size::BUTTON))
        .font_weight(FontWeight::MEDIUM)
        .bg(ThemeTokens::color(if active {
            tokens.surface_active_item
        } else {
            tokens.surface_button_secondary
        }))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
        .text_color(ThemeTokens::color(tokens.text_primary))
        .child(label.to_string())
}

/// Sleek, minimal pill toggle switch for boolean settings.
pub(super) fn toggle_switch(
    id: (&'static str, usize),
    checked: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .active(|s| s.opacity(0.8))
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(40.0))
        .h(px(23.0))
        .p(px(2.5))
        .rounded_full()
        .bg(ThemeTokens::color(if checked {
            tokens.accent
        } else {
            tokens.surface_subtle
        }))
        .when(!checked, |el| {
            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
        })
        .flex()
        .items_center()
        .when(checked, |el| el.justify_end())
        .when(!checked, |el| el.justify_start())
        .child(
            div()
                .size(px(18.0))
                .rounded_full()
                .bg(ThemeTokens::color(if checked {
                    0xF6F7F9FF
                } else {
                    tokens.text_secondary
                })),
        )
}

/// Consistent destructive action button styled with the theme danger token.
pub(super) fn danger_pill(
    id: (&'static str, usize),
    label: &str,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .active(|s| s.opacity(0.8))
        .cursor_pointer()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(tokens.danger))
        .bg(ThemeTokens::color(tokens.status_danger_bg))
        .hover(|s| s.opacity(0.9))
        .text_size(px(font_size::BUTTON))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(tokens.danger))
        .child(label.to_string())
}

/// Compact rounded status pill pairing semantic foreground and background colors.
pub(super) fn status_badge(label: impl Into<String>, fg: u32, bg: u32) -> gpui::Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2()
        .py(px(2.0))
        .rounded_full()
        .bg(ThemeTokens::color(bg))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(fg))
        .child(label.into())
}

/// Expandable row header with a leading chevron for progressive disclosure.
pub(super) fn disclosure_row(
    id: (&'static str, usize),
    title: impl Into<String>,
    summary: Option<&str>,
    expanded: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let icon = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let mut left = div()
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
                .child(title.into()),
        );
    if let Some(summary) = summary {
        left = left.child(
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(summary.to_string()),
        );
    }
    div()
        .id(id)
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .cursor_pointer()
        .w_full()
        .px(px(11.0))
        .py(px(9.0))
        .rounded(px(radius::ROW))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
        .flex()
        .items_center()
        .gap_2()
        .child(lucide_icon(icon, 14.0, tokens.text_muted))
        .child(left)
}

/// Unified compact single-line search bar with caret and optional clear button.
pub(super) fn inline_search_bar(
    app: &ZealGuiApp,
    id: &'static str,
    value: &str,
    placeholder: &'static str,
    focus: SettingsFocus,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Stateful<gpui::Div> {
    let focused = app.state.settings.focus == focus;
    let empty = value.is_empty();
    let clear_id = format!("{id}-clear");
    div()
        .id(id)
        .cursor_text()
        .flex_1()
        .min_w_0()
        .h(px(32.0))
        .px_2p5()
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
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .when(focused && empty, |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(ThemeTokens::color(if empty {
                            tokens.text_muted
                        } else {
                            tokens.text_primary
                        }))
                        .child(if empty {
                            placeholder.to_string()
                        } else {
                            sanitize_single_line(value)
                        }),
                )
                .when(focused && !empty, |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                }),
        )
        .when(!empty, |row| {
            row.child(
                div()
                    .id(gpui::SharedString::from(clear_id))
                    .cursor_pointer()
                    .p_0p5()
                    .rounded_full()
                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(lucide_icon(Icon::X, 11.0, tokens.text_muted))
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        match focus {
                            SettingsFocus::MemoryFilter => app.state.settings.memory_filter.clear(),
                            SettingsFocus::HistorySearch => {
                                app.state.settings.history_query.clear();
                                app.search_history(cx);
                            }
                            SettingsFocus::AuditFilter => app.state.settings.audit_filter.clear(),
                            SettingsFocus::ProjectSearch => app.state.projects_page.search.clear(),
                            SettingsFocus::ArchiveSearch => {
                                app.state.projects_page.archive_search.clear();
                            }
                            other => {
                                app.state.settings.clear_extension_search(other);
                            }
                        }
                        cx.notify();
                    })),
            )
        })
        .on_click(cx.listener(move |app, _ev, _w, cx| {
            app.state.settings.focus = focus;
            cx.notify();
        }))
}

/// Shared title, top-right actions, reserved description block, and
/// full-column filter slot for Skills, Plugins, MCP, Hooks, and GitHub so the
/// filter sits at identical geometry across all five pages.
#[allow(clippy::too_many_arguments)]
pub(super) fn extension_page_header(
    app: &ZealGuiApp,
    title: &str,
    description: &str,
    actions: Option<gpui::Div>,
    search_id: &'static str,
    search_value: &str,
    search_placeholder: &'static str,
    search_focus: SettingsFocus,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let title_row = div()
        .w_full()
        .px(px(16.0))
        .min_h(px(30.0))
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_x_3()
        .gap_y_2()
        .child(
            div()
                .flex_1()
                .min_w(px(180.0))
                .min_h(px(30.0))
                .flex()
                .items_center()
                .child(
                    div()
                        .text_size(px(font_size::PAGE_TITLE))
                        .line_height(px(26.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(title.to_owned()),
                ),
        )
        .when_some(actions, |row, actions| {
            row.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .pt(px(2.0))
                    .child(actions),
            )
        });

    let description_row = div()
        .w_full()
        .px(px(16.0))
        .min_h(px(38.0))
        .text_size(px(font_size::BASE))
        .line_height(px(19.0))
        .text_color(ThemeTokens::color(tokens.text_secondary))
        .child(description.to_owned());

    let search_row = div()
        .w_full()
        .flex()
        .items_center()
        .flex_shrink_0()
        .child(inline_search_bar(
            app,
            search_id,
            search_value,
            search_placeholder,
            search_focus,
            tokens,
            cx,
        ));

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .pb_1()
                .child(title_row)
                .child(description_row),
        )
        .child(search_row)
}

/// Calm empty state row with an inline `Clear filter` button for filtered extension lists.
pub(super) fn empty_filter_card_row(
    clear_id: &'static str,
    title: impl Into<String>,
    detail: &str,
    focus: SettingsFocus,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .pb_4()
        .child(empty_card_row(Icon::Search, title, Some(detail), tokens))
        .child(
            option_pill((clear_id, 0), "Clear filter", false, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.state.settings.clear_extension_search(focus);
                    app.state.settings.focus = focus;
                    cx.notify();
                },
            )),
        )
}

/// Calm empty state row rendered inside a [`grouped_card`].
pub(super) fn empty_card_row(
    icon: Icon,
    title: impl Into<String>,
    detail: Option<&str>,
    tokens: &ThemeTokens,
) -> gpui::Div {
    let mut col = div()
        .w_full()
        .px_4()
        .py_6()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1p5()
        .child(lucide_icon(icon, 18.0, tokens.text_muted))
        .child(
            div()
                .text_size(px(font_size::BASE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(title.into()),
        );
    if let Some(detail) = detail {
        col = col.child(
            div()
                .max_w(px(380.0))
                .text_center()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(detail.to_string()),
        );
    }
    col
}

pub(super) struct PickerOption<T> {
    pub value: T,
    pub label: String,
    pub font: Option<&'static str>,
    pub swatches: Option<[u32; 3]>,
    pub tooltip: Option<String>,
    pub selected: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn settings_picker<T: 'static>(
    app: &ZealGuiApp,
    key: &'static str,
    width: f32,
    trigger_label: &str,
    trigger_font: Option<&'static str>,
    trigger_swatches: Option<[u32; 3]>,
    trigger_color: Option<u32>,
    trigger_tooltip: Option<String>,
    options: Vec<PickerOption<T>>,
    on_select: impl Fn(&mut ZealGuiApp, &T, &mut gpui::Window, &mut Context<ZealGuiApp>)
    + Clone
    + 'static,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let open = app.settings_menu == Some(key);
    let render_label =
        |name: String, font: Option<&'static str>, swatches: Option<[u32; 3]>, color: u32| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .when_some(swatches, |row, colors| {
                    row.child(div().flex().gap_0p5().children(colors.map(|c| {
                        div()
                            .size(px(9.))
                            .rounded_full()
                            .border_1()
                            .border_color(ThemeTokens::color(tokens.border_subtle))
                            .bg(ThemeTokens::color(c))
                    })))
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(font_size::TRIGGER))
                        .when_some(font, |el, font| el.font_family(font))
                        .text_color(ThemeTokens::color(color))
                        .child(name),
                )
        };
    let trigger = div()
        .id(key)
        .tab_index(0)
        .focus(super::provider_login::focus_style(tokens))
        .w_full()
        .h(px(30.))
        .px_2p5()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(if open {
            tokens.border_focus
        } else {
            tokens.border_subtle
        }))
        .bg(ThemeTokens::color(tokens.surface_input_subtle))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
        .when_some(trigger_tooltip, |el, tip| {
            el.tooltip(super::text_tooltip(tip, tokens))
        })
        .child(render_label(
            trigger_label.to_string(),
            trigger_font,
            trigger_swatches,
            trigger_color.unwrap_or(tokens.text_primary),
        ))
        .child(lucide_icon(
            if open {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            },
            13.,
            tokens.text_secondary,
        ))
        .on_click(cx.listener(move |app, _, _, cx| {
            cx.stop_propagation();
            app.provider_account_menu = None;
            app.settings_menu = (!open).then_some(key);
            cx.notify();
        }));
    let wrap = div()
        .relative()
        .w(px(width))
        .max_w_full()
        .flex()
        .flex_col()
        .child(trigger);
    if !open {
        return wrap;
    }
    let mut list = div()
        .id(gpui::SharedString::from(format!("{key}-options")))
        .overflow_y_scroll()
        .max_h(px(254.))
        .w(px(width))
        .occlude()
        .rounded(px(radius::POPOVER))
        .p_1()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow_md();
    for (idx, option) in options.into_iter().enumerate() {
        let PickerOption {
            value,
            label,
            font,
            swatches,
            tooltip,
            selected,
        } = option;
        let on_select = on_select.clone();
        list = list.child(
            div()
                .id((key, idx))
                .tab_index(0)
                .focus(super::provider_login::focus_style(tokens))
                .h(px(29.))
                .px_2()
                .rounded(px(radius::ROW))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                .when_some(tooltip, |el, tip| {
                    el.tooltip(super::text_tooltip(tip, tokens))
                })
                .child(render_label(label, font, swatches, tokens.text_primary))
                .when(selected, |row| {
                    row.child(lucide_icon(Icon::Check, 13., tokens.text_primary))
                })
                .on_click(cx.listener(move |app, _, window, cx| {
                    cx.stop_propagation();
                    app.dismiss_settings_menus();
                    app.focus_handle.focus(window);
                    if !selected {
                        on_select(app, &value, window, cx);
                    }
                    cx.notify();
                })),
        );
    }
    wrap.child(
        deferred(
            anchored()
                .offset(point(px(0.), px(34.)))
                .snap_to_window_with_margin(px(8.))
                .child(
                    list.with_animation(
                        gpui::SharedString::from(format!("{key}-menu")),
                        Animation::new(popup_duration(app.state.appearance.reduced_motion))
                            .with_easing(ease_out_cubic),
                        |el, t| el.opacity(t),
                    ),
                ),
        )
        .with_priority(2),
    )
}

fn appearance_picker<T: Copy + Eq + 'static>(
    app: &ZealGuiApp,
    key: &'static str,
    active: T,
    choices: impl IntoIterator<Item = T>,
    describe: impl Fn(
        T,
    ) -> (
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<[u32; 3]>,
    ),
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Div {
    let (_, active_name, active_font, active_swatches) = describe(active);
    let options = choices
        .into_iter()
        .map(|value| {
            let (toml_key, name, font, swatches) = describe(value);
            PickerOption {
                value: format!("\"{toml_key}\""),
                label: name.to_string(),
                font,
                swatches,
                tooltip: None,
                selected: value == active,
            }
        })
        .collect();
    settings_picker(
        app,
        key,
        196.0,
        active_name,
        active_font,
        active_swatches,
        None,
        None,
        options,
        move |app, literal, _window, cx| {
            app.set_config_value("appearance", key, literal, cx);
        },
        tokens,
        cx,
    )
}

fn theme_sample(tokens: &ThemeTokens) -> gpui::Div {
    let line = |width, color| {
        div()
            .w(px(width))
            .h(px(3.))
            .rounded_full()
            .bg(ThemeTokens::color(color))
    };
    div()
        .flex()
        .w(px(108.))
        .h(px(58.))
        .rounded(px(8.))
        .overflow_hidden()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.surface_canvas))
        .child(
            div()
                .w(px(29.))
                .bg(ThemeTokens::color(tokens.surface_chrome))
                .px_1()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(line(14., tokens.text_secondary))
                .child(line(19., tokens.accent))
                .child(line(12., tokens.text_muted)),
        )
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .p_2()
                .gap_1()
                .child(line(45., tokens.text_primary))
                .child(line(56., tokens.text_muted))
                .child(line(30., tokens.text_muted))
                .child(
                    div()
                        .mt_auto()
                        .h(px(14.))
                        .rounded(px(5.))
                        .px_1()
                        .flex()
                        .items_center()
                        .justify_end()
                        .bg(ThemeTokens::color(tokens.surface_composer))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_subtle))
                        .child(
                            div()
                                .size(px(7.))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.accent)),
                        ),
                ),
        )
}

fn render_appearance_section(
    app: &ZealGuiApp,
    width: f32,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let pref = app.state.theme_preference;
    let surface = app.state.surface_style;
    let appearance = &app.state.appearance;
    let accent_input = &app.state.settings.accent_input;
    let accent_focused = app.state.settings.focus == SettingsFocus::AccentHex;
    let accent_valid = accent_input.trim().is_empty() || parse_hex_rgb(accent_input).is_some();

    let mut theme_row = segmented_group(tokens);
    for (idx, (label, val, is_active)) in [
        ("System", "system", pref == ThemePreference::System),
        ("Light", "light", pref == ThemePreference::Light),
        ("Dark", "dark", pref == ThemePreference::Dark),
    ]
    .into_iter()
    .enumerate()
    {
        let lit = format!("\"{val}\"");
        theme_row = theme_row.child(
            segment_pill(("app-theme", idx), label, is_active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("appearance", "theme_mode", &lit, cx);
                },
            )),
        );
    }

    let mut surface_row = segmented_group(tokens);
    for (idx, (label, val, is_active)) in [
        ("Solid", "solid", surface == SurfaceStyle::Solid),
        ("Frosted Glass", "frosted", surface == SurfaceStyle::Frosted),
    ]
    .into_iter()
    .enumerate()
    {
        let lit = format!("\"{val}\"");
        surface_row = surface_row.child(
            segment_pill(("app-surface", idx), label, is_active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("appearance", "surface_style", &lit, cx);
                },
            )),
        );
    }

    let mut accent_row = div().flex().items_center().gap_1();
    for (idx, (label, hex, swatch)) in ACCENT_PRESETS.iter().enumerate() {
        let active = appearance.accent_color.eq_ignore_ascii_case(hex);
        let lit = format!("\"{hex}\"");
        accent_row = accent_row.child(
            div()
                .id(("app-accent", idx))
                .tab_index(0)
                .focus(super::provider_login::focus_style(tokens))
                .tooltip(super::text_tooltip(
                    if hex.is_empty() {
                        "Use theme accent".to_owned()
                    } else {
                        format!("{label} · {hex}")
                    },
                    tokens,
                ))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                .cursor_pointer()
                .size(px(24.0))
                .rounded_full()
                .when(active, |el| {
                    el.border_2()
                        .border_color(ThemeTokens::color(tokens.text_primary))
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(px(if active { 14.0 } else { 16.0 }))
                        .rounded_full()
                        .bg(ThemeTokens::color(if hex.is_empty() {
                            appearance
                                .theme_preset
                                .preview_swatches(app.state.theme_mode)[2]
                        } else {
                            *swatch
                        })),
                )
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.settings.accent_input = (*hex).to_string();
                    app.set_config_value("appearance", "accent_color", &lit, cx);
                })),
        );
    }

    let ui_sz = appearance.ui_font_size;
    let mono_sz = appearance.mono_font_size;
    let density = appearance.density;
    let reduced = appearance.reduced_motion;
    let active_preset = appearance.theme_preset;
    let theme_mode = app.state.theme_mode;

    let opacity = appearance.window_opacity.clamp(35, 100);
    let opacity_frac = (f32::from(opacity - 35) / 65.0).clamp(0.0, 1.0);
    let opacity_bounds_slot = app.opacity_slider_bounds.clone();

    let preset_trigger = appearance_picker(
        app,
        "theme_preset",
        active_preset,
        ThemePreset::ALL,
        |p| {
            (
                p.as_config_str(),
                p.display_name(theme_mode),
                None,
                Some(p.preview_swatches(theme_mode)),
            )
        },
        tokens,
        cx,
    );
    let ui_font_trigger = appearance_picker(
        app,
        "ui_font",
        appearance.ui_font,
        UiFontPreset::ALL,
        |p| (p.as_config_str(), p.display_name(), p.font_family(), None),
        tokens,
        cx,
    );
    let mono_font_trigger = appearance_picker(
        app,
        "mono_font",
        appearance.mono_font,
        MonoFontPreset::ALL,
        |p| {
            (
                p.as_config_str(),
                p.display_name(),
                Some(p.font_family()),
                None,
            )
        },
        tokens,
        cx,
    );

    let opacity_control = div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .id("window-opacity-slider")
                .relative()
                .cursor_pointer()
                .w(px(172.0))
                .h(px(24.0))
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        app.opacity_dragging = true;
                        app.update_opacity_drag(ev.position.x, cx);
                    }),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(ThemeTokens::color(tokens.surface_subtle))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(opacity_frac))
                                .rounded_full()
                                .bg(ThemeTokens::color(tokens.accent)),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .left(px((opacity_frac * 158.0).clamp(0.0, 158.0)))
                        .size(px(14.0))
                        .rounded_full()
                        .bg(ThemeTokens::color(tokens.text_primary))
                        .border_2()
                        .border_color(ThemeTokens::color(tokens.surface_raised)),
                )
                .child(
                    canvas(
                        move |bounds, _w, _cx| {
                            *opacity_bounds_slot.borrow_mut() = Some(bounds);
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                ),
        )
        .child(
            div()
                .w(px(38.0))
                .text_size(px(font_size::TRIGGER))
                .font_family(MONO_FONT)
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(format!("{opacity}%")),
        );

    let custom = div()
        .flex()
        .items_center()
        .justify_end()
        .gap_2()
        .child(
            div()
                .id("accent-hex-input")
                .overflow_hidden()
                .cursor_text()
                .w(px(108.0))
                .h(px(30.0))
                .px_2p5()
                .rounded(px(radius::CONTROL))
                .when(!accent_valid || accent_focused, |el| {
                    el.border_1()
                        .border_color(ThemeTokens::color(if !accent_valid {
                            tokens.danger
                        } else {
                            tokens.border_focus
                        }))
                })
                .bg(ThemeTokens::color(tokens.surface_canvas))
                .flex()
                .items_center()
                .text_xs()
                .font_family(MONO_FONT)
                .text_color(ThemeTokens::color(if accent_input.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .when(accent_focused && accent_input.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .child(if accent_input.is_empty() {
                    "#rrggbb".to_string()
                } else {
                    sanitize_single_line(accent_input)
                })
                .when(accent_focused && !accent_input.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.settings.focus = SettingsFocus::AccentHex;
                    cx.notify();
                })),
        )
        .child(
            option_pill(("accent-apply", 0), "Apply", false, tokens)
                .h(px(30.0))
                .flex()
                .items_center()
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.apply_accent_input(cx);
                })),
        );
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading("Appearance", "", tokens))
        .child(
            grouped_card(tokens)
                .child(
                    search_row(app, "Theme mode", tokens)
                        .flex()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .px(px(11.))
                        .py_2()
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .items_center()
                                .child(theme_sample(tokens))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(px(font_size::BASE))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child("Theme mode"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(font_size::TRIGGER))
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child(active_preset.display_name(theme_mode)),
                                        ),
                                ),
                        )
                        .child(theme_row),
                )
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Theme preset",
                    None,
                    preset_trigger,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Accent color",
                    Some("Use the first swatch to restore the theme accent."),
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(width < 840., |el| el.flex_col().items_end())
                        .child(accent_row)
                        .child(custom),
                    tokens,
                ))
                .when(!accent_valid, |card| {
                    card.child(
                        div()
                            .px_3()
                            .pb_2()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child("Enter six hex digits after #, or clear the field to reset."),
                    )
                })
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Window surface",
                    None,
                    surface_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Window opacity",
                    None,
                    opacity_control,
                    tokens,
                )),
        )
        .child(group_label("Motion", tokens))
        .child(grouped_card(tokens).child(setting_row(
            app,
            "Reduced motion",
            Some("Skip sliding panels and animated transitions."),
            toggle_switch(("reduced-motion", 0), reduced, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    let next = if reduced { "false" } else { "true" };
                    app.set_config_value("appearance", "reduced_motion", next, cx);
                },
            )),
            tokens,
        )))
        .child(group_label("Typography & layout", tokens))
        .child({
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Interface font",
                    Some("Menus and conversations."),
                    ui_font_trigger,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Code & terminal font",
                    Some("Code, diffs and terminal output."),
                    mono_font_trigger,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Interface font size",
                    None,
                    stepper_pill(
                        format!("{ui_sz} px"),
                        icon_pill(("ui-fs", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(ui_sz, -1, 8..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "appearance",
                                    "ui_font_size",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("ui-fs", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(ui_sz, 1, 0..=32) else {
                                    return;
                                };
                                app.set_config_value(
                                    "appearance",
                                    "ui_font_size",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        tokens,
                    ),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "Monospace font size",
                    None,
                    stepper_pill(
                        format!("{mono_sz} px"),
                        icon_pill(("mono-fs", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(mono_sz, -1, 8..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "appearance",
                                    "mono_font_size",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("mono-fs", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(mono_sz, 1, 0..=32) else {
                                    return;
                                };
                                app.set_config_value(
                                    "appearance",
                                    "mono_font_size",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        tokens,
                    ),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    "UI density",
                    Some("Adjust spacing across sidebars and controls."),
                    segmented_group(tokens)
                        .child(
                            segment_pill(
                                ("density", 0),
                                "Comfortable",
                                density == UiDensity::Comfortable,
                                tokens,
                            )
                            .on_click(cx.listener(
                                |app, _ev, _w, cx| {
                                    app.set_config_value(
                                        "appearance",
                                        "density",
                                        "\"comfortable\"",
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            segment_pill(
                                ("density", 1),
                                "Compact",
                                density == UiDensity::Compact,
                                tokens,
                            )
                            .on_click(cx.listener(
                                |app, _ev, _w, cx| {
                                    app.set_config_value(
                                        "appearance",
                                        "density",
                                        "\"compact\"",
                                        cx,
                                    );
                                },
                            )),
                        ),
                    tokens,
                ))
        })
}

fn render_notifications_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let cfg = &app.state.settings.parsed_config;
    let master = cfg.queue.notifications_enabled;
    let n = &cfg.notifications;

    let toggle_row = |id: (&'static str, usize),
                      label: &'static str,
                      desc: &'static str,
                      table: &'static str,
                      key: &'static str,
                      value: bool,
                      cx: &mut Context<ZealGuiApp>| {
        setting_row(
            app,
            label,
            Some(desc),
            toggle_switch(id, value, tokens).on_click(cx.listener(move |app, _ev, _w, cx| {
                let next = if value { "false" } else { "true" };
                app.set_config_value(table, key, next, cx);
            })),
            tokens,
        )
    };

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading(
            "Notifications",
            "Choose when Zeal sends a desktop alert.",
            tokens,
        ))
        .child(group_label("Delivery", tokens))
        .child(
            grouped_card(tokens)
                .child(toggle_row(
                    ("notif-master", 0),
                    "Desktop notifications",
                    if master {
                        "Your system notification settings also apply."
                    } else {
                        "Delivery is off. Your choices below are kept for later."
                    },
                    "queue",
                    "notifications_enabled",
                    master,
                    cx,
                ))
                .child(row_divider(tokens))
                .child(toggle_row(
                    ("notif-unfocused", 4),
                    "Only when Zeal is in the background",
                    "Mute desktop alerts while a Zeal window is focused.",
                    "notifications",
                    "only_when_unfocused",
                    n.only_when_unfocused,
                    cx,
                )),
        )
        .child(group_label("Notify me when", tokens))
        .child(
            grouped_card(tokens)
                .child(toggle_row(
                    ("notif-done", 1),
                    "Task and turn completed",
                    "A chat turn or background task finishes.",
                    "notifications",
                    "task_completed",
                    n.task_completed,
                    cx,
                ))
                .child(row_divider(tokens))
                .child(toggle_row(
                    ("notif-fail", 2),
                    "Errors and failures",
                    "A chat turn or background task stops with an error.",
                    "notifications",
                    "task_failed",
                    n.task_failed,
                    cx,
                ))
                .child(row_divider(tokens))
                .child(toggle_row(
                    ("notif-perm", 3),
                    "Permission approval required",
                    "An agent needs your decision to continue.",
                    "notifications",
                    "approval_required",
                    n.approval_required,
                    cx,
                )),
        )
}

/// The lines of a multi-line editor, with the cursor if `focus` has it. A click on a line
/// moves the cursor there, except in a text that nobody edits (`SettingsFocus::None`).
pub(super) fn render_editor_lines(
    app: &ZealGuiApp,
    text: &str,
    focus: SettingsFocus,
    placeholder: &str,
    cx: &mut Context<ZealGuiApp>,
) -> Vec<gpui::AnyElement> {
    let settings = &app.state.settings;
    let cursor = (focus != SettingsFocus::None && settings.focus == focus)
        .then(|| settings.cursor.line_and_offset(text));
    let line_height = px(app.state.appearance.mono_row_height_px());
    editor_lines(text, cursor, placeholder)
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            div()
                .id(("editor-line", index))
                .w_full()
                .min_h(line_height)
                .line_height(line_height)
                .child(line)
                .when(focus != SettingsFocus::None, |el| {
                    el.on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.state.settings.focus_editor(focus, index);
                        cx.notify();
                    }))
                })
                .into_any_element()
        })
        .collect()
}

fn render_raw_toml_editor(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let mono_px = app.state.appearance.mono_px();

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
                .child(div().flex_1().min_w_0().child(section_heading(
                    "Raw config.toml Editor",
                    "Edit any setting directly. A file with an error or a secret is not saved.",
                    tokens,
                )))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .gap_1p5()
                        .child(
                            option_pill(("raw-reload", 0), "Reload Latest", false, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.reload_raw_editor();
                                    app.send(ClientCommand::GetSettings);
                                    cx.notify();
                                })),
                        )
                        .child(
                            option_pill(
                                ("raw-save", 0),
                                "Save (Ctrl+S)",
                                settings.raw_editor_dirty && !settings.raw_editor_outdated,
                                tokens,
                            )
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                app.save_raw_settings_editor(cx);
                            })),
                        ),
                ),
        )
        .when(settings.raw_editor_outdated, |el| {
            el.child(
                div()
                    .p_2p5()
                    .rounded_md()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.warning))
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child("The settings file changed elsewhere. Your unsaved text was preserved; reload before saving."),
                    )
                    .child(
                        option_pill(("raw-outdated-reload", 0), "Reload", true, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                app.state.settings.reload_raw_editor();
                                cx.notify();
                            }),
                        ),
                    ),
            )
        })
        .child(
            div()
                .id("raw-toml-buffer")
                .cursor_text()
                .min_h(px(340.0))
                .max_h(px(460.0))
                .overflow_y_scroll()
                .p_3()
                .rounded_2xl()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.bg_code))
                .font_family(MONO_FONT)
                .text_size(px(mono_px))
                .text_color(ThemeTokens::color(if settings.raw_editor_text().is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .track_scroll(&app.editor_scroll)
                .children(render_editor_lines(
                    app,
                    settings.raw_editor_text(),
                    SettingsFocus::RawToml,
                    "# The file is empty, so all settings have their default. Click here to type.",
                    cx,
                ))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state
                        .settings
                        .focus_editor(SettingsFocus::RawToml, usize::MAX);
                    cx.notify();
                })),
        )
}
