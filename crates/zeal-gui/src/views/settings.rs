//! Full GPUI Settings overlay (`Ctrl/Cmd+,`) with 20-section left navigation rail,
//! live Appearance controls, masked Keychain API key entry, Skills Hub (`SKILL.md`
//! viewer/editor + New Skill wizard), Audit Log, Memory Browser, Usage export,
//! Data & Storage cleanup, and comment-preserving raw `config.toml` editor.

mod about;
mod browser;
mod general;
mod git;
mod keybindings;
mod permissions;
mod projects;
mod provider_availability;

use crate::actions::{PendingConfirmation, sanitize_single_line, sanitize_untrusted_text};
use crate::anim::{ease_out_cubic, popup_duration};
use crate::fonts::{MonoFontPreset, UiFontPreset};
use crate::icons::{Icon, lucide_icon, provider_brand_color, provider_logo};
use crate::models::ProviderBrand;
use crate::settings_model::{
    PROFILE_RANGES, SettingsFocus, SettingsGroup, SettingsSection, api_key_source_label,
    can_edit_skill, editor_lines, export_usage_csv, export_usage_json, format_bytes,
    format_compact_number, format_cost_micros, provider_label, step_value, usage_query_days,
    validate_skill_markdown,
};
use crate::theme::{
    SurfaceStyle, ThemePreference, ThemePreset, ThemeTokens, UiDensity, font_size, parse_hex_rgb,
    radius,
};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar, profile};
use gpui::{
    Animation, AnimationExt, BoxShadow, ClipboardItem, Context, FontWeight, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Styled, canvas, deferred, div,
    point, prelude::*, px, relative, rgba,
};
use zeal_protocol::{
    ApiKeySource, BackendKind, ClientCommand, ExtensionScope, GitHubCredentialRole,
    GitHubTokenInput, LlmProviderKind, McpServerState, MemoryProvenance, MemoryScope,
    ProviderHealthStatus, SkillState,
};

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
        SettingsSection::About => Icon::Info,
    }
}

pub(crate) fn render_settings_overlay(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let compact = app.state.appearance.density.is_compact();

    let search_query = &settings.section_search;
    let search_focused = settings.focus == SettingsFocus::SectionSearch;
    let search_trimmed = search_query.trim();
    let matching_sections: Vec<SettingsSection> = SettingsSection::ALL
        .into_iter()
        .filter(|section| section.matches_query(search_query))
        .collect();
    let show_raw_match = !search_trimmed.is_empty()
        && ("raw config.toml toml editor configuration".contains(&search_trimmed.to_lowercase())
            || search_trimmed
                .split_whitespace()
                .all(|t| "raw config.toml editor configuration".contains(&t.to_lowercase())));

    let any_saving = settings.saving_config
        || settings.saving_skill
        || settings.saving_api_key
        || settings.cleaning_worktrees;

    let search_box = div()
        .id("settings-section-search")
        .cursor_text()
        .mx_2p5()
        .mb_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(radius::CONTROL))
        .when(search_focused, |el| {
            el.border_1()
                .border_color(ThemeTokens::color(tokens.border_focus))
        })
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
                        cx.notify();
                    })),
            )
        })
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.state.settings.focus = SettingsFocus::SectionSearch;
            cx.notify();
        }));

    let mut rail_list = div()
        .id("settings-nav-rail")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_2()
        .pb_2()
        .flex()
        .flex_col()
        .gap_0p5();

    let mut nav_uid = 0usize;
    let is_searching = !search_trimmed.is_empty();
    if is_searching {
        for section in matching_sections.iter().copied() {
            let selected = !settings.raw_editor_open && settings.section == section;
            let icon_color = if selected {
                tokens.text_primary
            } else {
                tokens.text_muted
            };
            let idx = nav_uid;
            nav_uid += 1;
            rail_list = rail_list.child(
                div()
                    .id(("settings-nav", idx))
                    .cursor_pointer()
                    .px_2p5()
                    .py(px(if compact { 5.0 } else { 6.5 }))
                    .rounded(px(radius::ROW))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(font_size::BASE))
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .when(selected, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_active_item))
                    })
                    .when(!selected, |el| {
                        el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                    })
                    .text_color(ThemeTokens::color(if selected {
                        tokens.text_primary
                    } else {
                        tokens.text_secondary
                    }))
                    .child(lucide_icon(section_icon(section), 14.0, icon_color))
                    .child(div().min_w_0().truncate().child(section.label()))
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.select_settings_section(section, cx);
                    })),
            );
        }
    } else {
        for (g_idx, group) in SettingsGroup::ALL.into_iter().enumerate() {
            let group_sections: Vec<SettingsSection> = matching_sections
                .iter()
                .copied()
                .filter(|s| s.group() == group)
                .collect();
            if group_sections.is_empty() {
                continue;
            }
            rail_list = rail_list.child(
                div()
                    .px_2p5()
                    .pt(px(if g_idx == 0 { 4.0 } else { 12.0 }))
                    .pb_1()
                    .text_size(px(font_size::SECTION_HEADER))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(group.label()),
            );
            for section in group_sections {
                let selected = !settings.raw_editor_open && settings.section == section;
                let icon_color = if selected {
                    tokens.text_primary
                } else {
                    tokens.text_muted
                };
                let idx = nav_uid;
                nav_uid += 1;
                rail_list = rail_list.child(
                    div()
                        .id(("settings-nav", idx))
                        .cursor_pointer()
                        .px_2p5()
                        .py(px(if compact { 5.0 } else { 6.5 }))
                        .rounded(px(radius::ROW))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(font_size::BASE))
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .when(selected, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_active_item))
                        })
                        .when(!selected, |el| {
                            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        })
                        .text_color(ThemeTokens::color(if selected {
                            tokens.text_primary
                        } else {
                            tokens.text_secondary
                        }))
                        .child(lucide_icon(section_icon(section), 14.0, icon_color))
                        .child(div().min_w_0().truncate().child(section.label()))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.select_settings_section(section, cx);
                        })),
                );
            }
        }
    }

    if show_raw_match {
        let selected = settings.raw_editor_open;
        rail_list = rail_list.child(
            div()
                .id("settings-nav-raw-match")
                .cursor_pointer()
                .px_2p5()
                .py(px(if compact { 5.0 } else { 6.5 }))
                .rounded(px(radius::ROW))
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(font_size::BASE))
                .when(selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .when(!selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
                .text_color(ThemeTokens::color(if selected {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .child(lucide_icon(
                    Icon::FileText,
                    14.0,
                    if selected {
                        tokens.text_primary
                    } else {
                        tokens.text_muted
                    },
                ))
                .child(div().min_w_0().truncate().child("Raw config.toml"))
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.settings.open_raw_editor();
                    cx.notify();
                })),
        );
    }

    if matching_sections.is_empty() && !show_raw_match {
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
        .w(px(224.0))
        .flex_shrink_0()
        .min_h_0()
        .pt_4()
        .pb_3()
        .rounded_l(px(radius::MODAL))
        .bg(ThemeTokens::color(tokens.surface_chrome))
        .flex()
        .flex_col()
        .child(
            div()
                .px_4()
                .pb_3()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Settings"),
                )
                .when(any_saving, |row| {
                    row.child(
                        div()
                            .px_2()
                            .py(px(1.0))
                            .rounded_full()
                            .bg(ThemeTokens::color(tokens.surface_subtle))
                            .text_size(px(10.5))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("Saving…"),
                    )
                }),
        )
        .child(search_box)
        .child(rail_list)
        .child(
            div().px_2().pt_3().child(
                div()
                    .id("toggle-raw-toml-btn")
                    .cursor_pointer()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(radius::ROW))
                    .when(settings.raw_editor_open, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_active_item))
                    })
                    .when(!settings.raw_editor_open, |el| {
                        el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                    })
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(font_size::BASE))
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
                    .child(lucide_icon(
                        Icon::FileText,
                        14.0,
                        if settings.raw_editor_open {
                            tokens.text_primary
                        } else {
                            tokens.text_muted
                        },
                    ))
                    .child(if settings.raw_editor_open {
                        "Back to Controls"
                    } else {
                        "Raw config.toml"
                    })
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if app.state.settings.raw_editor_open {
                            app.state.settings.raw_editor_open = false;
                            app.state.settings.focus = SettingsFocus::None;
                        } else {
                            app.state.settings.open_raw_editor();
                        }
                        cx.notify();
                    })),
            ),
        );

    let body_content = if settings.raw_editor_open {
        render_raw_toml_editor(app, tokens, cx).into_any_element()
    } else {
        match settings.section {
            SettingsSection::Profile => {
                profile::render_profile_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::About => {
                about::render_about_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::General => {
                general::render_general_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Appearance => {
                render_appearance_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Notifications => {
                render_notifications_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Models => render_models_section(app, tokens, cx).into_any_element(),
            SettingsSection::Agents => render_agents_section(app, tokens, cx).into_any_element(),
            SettingsSection::SkillsHub => {
                render_skills_hub_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Plugins => render_plugins_section(app, tokens, cx).into_any_element(),
            SettingsSection::McpServers => render_mcp_section(app, tokens, cx).into_any_element(),
            SettingsSection::Permissions => {
                permissions::render_permissions_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Hooks => render_hooks_section(app, tokens, cx).into_any_element(),
            SettingsSection::ContextMemory => {
                render_context_memory_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::BrowserPreview => {
                browser::render_browser_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Usage => render_usage_section(app, tokens, cx).into_any_element(),
            SettingsSection::Keybindings => {
                keybindings::render_keybindings_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::GitWorktrees => {
                git::render_git_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::DataStorage => {
                render_data_storage_section(app, tokens, cx).into_any_element()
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
        .id("settings-backdrop")
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(ThemeTokens::color(tokens.modal_backdrop))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.request_close_settings(cx);
        }))
        .child(
            div()
                .id("settings-modal")
                .relative()
                .w_full()
                .max_w(px(1060.0))
                .h_full()
                .max_h(px(720.0))
                .rounded(px(radius::MODAL))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.surface_chrome))
                .shadow_lg()
                .overflow_hidden()
                .flex()
                .flex_row()
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    cx.stop_propagation();
                    if app.theme_preset_menu_open
                        || app.ui_font_menu_open
                        || app.mono_font_menu_open
                    {
                        app.theme_preset_menu_open = false;
                        app.ui_font_menu_open = false;
                        app.mono_font_menu_open = false;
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
                        .rounded_r(px(radius::MODAL))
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
                                    .child(format!(
                                        "config.toml: {}",
                                        sanitize_single_line(problem)
                                    )),
                            )
                        })
                        // Feedback banner
                        .when_some(settings.feedback_message.clone(), |el, msg| {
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
                                .track_scroll(&app.settings_scroll)
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .overflow_y_scroll()
                                .px(px(36.0))
                                .py(px(32.0))
                                .child(
                                    div()
                                        .w_full()
                                        .max_w(px(660.0))
                                        .mx_auto()
                                        .child(body_content),
                                ),
                        )
                        // Floating top-right close button
                        .child(
                            div()
                                .id("close-settings-btn")
                                .cursor_pointer()
                                .absolute()
                                .top(px(14.0))
                                .right(px(16.0))
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(radius::CONTROL))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(lucide_icon(Icon::X, 14.5, tokens.text_muted))
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.request_close_settings(cx);
                                })),
                        ),
                )
                .with_animation(
                    "settings-modal-enter",
                    Animation::new(dur).with_easing(ease_out_cubic),
                    |el, delta| el.opacity(delta).mt(px((1.0 - delta) * 12.0)),
                ),
        )
        .with_animation(
            "settings-backdrop-enter",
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
        .flex()
        .flex_col()
        .gap_1()
        .pb_3()
        .child(
            div()
                .text_size(px(font_size::PAGE_TITLE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(font_size::BASE))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(subtitle.to_string()),
        )
}

/// Calm muted group label placed directly above a [`grouped_card`].
pub(super) fn group_label(title: &str, tokens: &ThemeTokens) -> impl IntoElement {
    div()
        .px_1()
        .pt_2()
        .text_size(px(font_size::SECTION_HEADER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(tokens.text_muted))
        .child(title.to_string())
}

/// Unified tonal rounded settings card holding generously spaced rows (zero ruled dividers).
pub(super) fn grouped_card(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w_full()
        .p_1p5()
        .rounded(px(radius::CARD))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .overflow_hidden()
        .flex()
        .flex_col()
}

/// Subtle vertical breathing space between rows inside a [`grouped_card`] (no ruled lines).
pub(super) fn row_divider(_tokens: &ThemeTokens) -> gpui::Div {
    div().w_full().h(px(2.0))
}

/// Standard horizontal setting row inside a [`grouped_card`]: title + optional
/// muted description on the left, right-aligned control on the right.
pub(super) fn setting_row(
    title: impl Into<String>,
    description: Option<&str>,
    control: impl IntoElement,
    tokens: &ThemeTokens,
) -> gpui::Div {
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
    if let Some(desc) = description {
        left = left.child(
            div()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(desc.to_string()),
        );
    }
    div()
        .w_full()
        .px(px(14.0))
        .py(px(12.0))
        .rounded(px(radius::ROW))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_4()
        .child(left)
        .child(div().flex_shrink_0().child(control))
}

pub(super) fn setting_card(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w_full()
        .p_4()
        .rounded(px(radius::CARD))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_raised))
        .flex()
        .flex_col()
        .gap_3()
}

pub(crate) fn segmented_group(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .flex_shrink_0()
        .p(px(2.0))
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .flex()
        .flex_row()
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
        .cursor_pointer()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2p5()
        .py_1()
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
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(36.0))
        .h(px(20.0))
        .p(px(2.0))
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
                .size(px(16.0))
                .rounded_full()
                .bg(ThemeTokens::color(if checked {
                    0xF6F7F9FF
                } else {
                    tokens.text_secondary
                })),
        )
}

fn render_appearance_section(
    app: &ZealGuiApp,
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
        ("Dark", "dark", pref == ThemePreference::Dark),
        ("Light", "light", pref == ThemePreference::Light),
        ("System", "system", pref == ThemePreference::System),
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

    let mut accent_row = div().flex().items_center().gap_2();
    for (idx, (_label, hex, swatch)) in ACCENT_PRESETS.iter().enumerate() {
        let active = appearance.accent_color.eq_ignore_ascii_case(hex);
        let lit = format!("\"{hex}\"");
        accent_row = accent_row.child(
            div()
                .id(("app-accent", idx))
                .cursor_pointer()
                .size(px(26.0))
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
                        .size(px(if active { 16.0 } else { 20.0 }))
                        .rounded_full()
                        .bg(ThemeTokens::color(*swatch)),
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
    let preset_open = app.theme_preset_menu_open;
    let opacity = appearance.window_opacity.clamp(35, 100);
    let opacity_frac = (f32::from(opacity - 35) / 65.0).clamp(0.0, 1.0);
    let opacity_bounds_slot = app.opacity_slider_bounds.clone();

    let active_swatches = active_preset.preview_swatches(theme_mode);
    let dur = popup_duration(app.state.appearance.reduced_motion);
    let preset_w = 196.0_f32;

    let mut preset_list = div()
        .id("theme-preset-list")
        .w_full()
        .max_h(px(268.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(1.0));

    for (idx, preset) in ThemePreset::ALL.into_iter().enumerate() {
        let selected = preset == active_preset;
        let swatches = preset.preview_swatches(theme_mode);
        let lit = format!("\"{}\"", preset.as_config_str());
        preset_list = preset_list.child(
            div()
                .id(("theme-preset-opt", idx))
                .cursor_pointer()
                .w_full()
                .h(px(28.0))
                .px_2()
                .rounded(px(radius::ROW))
                .when(selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .when(!selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
                .flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.state.appearance.theme_preset = preset;
                    app.theme_preset_menu_open = false;
                    app.set_config_value("appearance", "theme_preset", &lit, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .children(swatches.into_iter().map(|c| {
                                    div()
                                        .size(px(8.0))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.border_subtle))
                                        .bg(ThemeTokens::color(c))
                                })),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(preset.display_name(theme_mode)),
                        ),
                )
                .when(selected, |row| {
                    row.child(lucide_icon(Icon::Check, 12.0, tokens.text_primary))
                }),
        );
    }

    let preset_menu = div()
        .id("theme-preset-popover")
        .occlude()
        .absolute()
        .top_full()
        .left_0()
        .mt(px(4.0))
        .w(px(preset_w))
        .p_1()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow(vec![BoxShadow {
            color: rgba(0x0000_0052).into(),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(20.0),
            spread_radius: px(0.0),
        }])
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                cx.stop_propagation();
            }),
        )
        .child(preset_list);

    let preset_trigger = div()
        .relative()
        .w(px(preset_w))
        .flex_shrink_0()
        .child(
            div()
                .id("theme-preset-dropdown-btn")
                .cursor_pointer()
                .w_full()
                .h(px(30.0))
                .px_2p5()
                .rounded(px(radius::CONTROL))
                .bg(ThemeTokens::color(if preset_open {
                    tokens.surface_active_item
                } else {
                    tokens.surface_subtle
                }))
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                    }),
                )
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.ui_font_menu_open = false;
                    app.mono_font_menu_open = false;
                    app.theme_preset_menu_open = !app.theme_preset_menu_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .children(active_swatches.into_iter().map(|c| {
                                    div()
                                        .size(px(8.5))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(ThemeTokens::color(tokens.border_subtle))
                                        .bg(ThemeTokens::color(c))
                                })),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(active_preset.display_name(theme_mode)),
                        ),
                )
                .child(lucide_icon(
                    if preset_open {
                        Icon::ChevronUp
                    } else {
                        Icon::ChevronDown
                    },
                    12.5,
                    tokens.text_muted,
                )),
        )
        .when(preset_open, |wrap| {
            wrap.child(
                deferred(preset_menu.with_animation(
                    "theme-preset-enter",
                    Animation::new(dur).with_easing(ease_out_cubic),
                    |el, delta| el.opacity(delta).mt(px(delta * 4.0)),
                ))
                .with_priority(2),
            )
        });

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

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Appearance",
            "Live theme, presets, window surface, opacity, accent color, typography, and motion.",
            tokens,
        ))
        .child(group_label("Theme & surface", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    "Theme mode",
                    Some("Follow your OS appearance or lock to dark or light."),
                    theme_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Theme preset",
                    Some("Built-in dark and light color palettes."),
                    preset_trigger,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Window surface",
                    Some("Choose solid opacity or native frosted glass blur."),
                    surface_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Window opacity",
                    Some("Fine-tune window translucency (35%–100%)."),
                    opacity_control,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(
                    div()
                        .w_full()
                        .px(px(14.0))
                        .py(px(12.0))
                        .rounded(px(radius::ROW))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_4()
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
                                                .child("Accent color"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(font_size::TRIGGER))
                                                .text_color(ThemeTokens::color(
                                                    tokens.text_secondary,
                                                ))
                                                .child("Used for active switches, cursors, and badges."),
                                        ),
                                )
                                .child(div().flex_shrink_0().child(accent_row)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(
                                    div()
                                        .id("accent-hex-input")
                                        .cursor_text()
                                        .w(px(108.0))
                                        .h(px(30.0))
                                        .px_2p5()
                                        .rounded(px(radius::CONTROL))
                                        .when(!accent_valid || accent_focused, |el| {
                                            el.border_1().border_color(ThemeTokens::color(
                                                if !accent_valid {
                                                    tokens.danger
                                                } else {
                                                    tokens.border_focus
                                                },
                                            ))
                                        })
                                        .bg(ThemeTokens::color(tokens.surface_canvas))
                                        .flex()
                                        .items_center()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(ThemeTokens::color(
                                            if accent_input.is_empty() {
                                                tokens.text_muted
                                            } else {
                                                tokens.text_primary
                                            },
                                        ))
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
                                ),
                        ),
                ),
        )
        .child(group_label("Typography & layout", tokens))
        .child({
            let active_ui_font = appearance.ui_font;
            let active_mono_font = appearance.mono_font;
            let ui_font_open = app.ui_font_menu_open;
            let mono_font_open = app.mono_font_menu_open;

            let mut ui_font_list = div()
                .id("ui-font-list")
                .w_full()
                .flex()
                .flex_col()
                .gap(px(1.0));
            for (idx, preset) in UiFontPreset::ALL.into_iter().enumerate() {
                let selected = preset == active_ui_font;
                let lit = format!("\"{}\"", preset.as_config_str());
                ui_font_list = ui_font_list.child(
                    div()
                        .id(("ui-font-opt", idx))
                        .cursor_pointer()
                        .w_full()
                        .h(px(28.0))
                        .px_2()
                        .rounded(px(radius::ROW))
                        .when(selected, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_active_item))
                        })
                        .when(!selected, |el| {
                            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.state.appearance.ui_font = preset;
                            app.ui_font_menu_open = false;
                            app.set_config_value("appearance", "ui_font", &lit, cx);
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when_some(preset.font_family(), |el, fam| el.font_family(fam))
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(preset.display_name()),
                        )
                        .when(selected, |row| {
                            row.child(lucide_icon(Icon::Check, 12.0, tokens.text_primary))
                        }),
                );
            }

            let ui_font_menu = div()
                .id("ui-font-popover")
                .occlude()
                .absolute()
                .top_full()
                .left_0()
                .mt(px(4.0))
                .w(px(preset_w))
                .p_1()
                .rounded(px(radius::POPOVER))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.popover_bg()))
                .shadow(vec![BoxShadow {
                    color: rgba(0x0000_0052).into(),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(20.0),
                    spread_radius: px(0.0),
                }])
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                    }),
                )
                .child(ui_font_list);

            let ui_font_trigger = div()
                .relative()
                .w(px(preset_w))
                .flex_shrink_0()
                .child(
                    div()
                        .id("ui-font-dropdown-btn")
                        .cursor_pointer()
                        .w_full()
                        .h(px(30.0))
                        .px_2p5()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(if ui_font_open {
                            tokens.surface_active_item
                        } else {
                            tokens.surface_subtle
                        }))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.theme_preset_menu_open = false;
                            app.mono_font_menu_open = false;
                            app.ui_font_menu_open = !app.ui_font_menu_open;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when_some(active_ui_font.font_family(), |el, fam| {
                                    el.font_family(fam)
                                })
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(active_ui_font.display_name()),
                        )
                        .child(lucide_icon(
                            if ui_font_open {
                                Icon::ChevronUp
                            } else {
                                Icon::ChevronDown
                            },
                            12.5,
                            tokens.text_muted,
                        )),
                )
                .when(ui_font_open, |wrap| {
                    wrap.child(
                        deferred(ui_font_menu.with_animation(
                            "ui-font-enter",
                            Animation::new(dur).with_easing(ease_out_cubic),
                            |el, delta| el.opacity(delta).mt(px(delta * 4.0)),
                        ))
                        .with_priority(2),
                    )
                });

            let mut mono_font_list = div()
                .id("mono-font-list")
                .w_full()
                .flex()
                .flex_col()
                .gap(px(1.0));
            for (idx, preset) in MonoFontPreset::ALL.into_iter().enumerate() {
                let selected = preset == active_mono_font;
                let lit = format!("\"{}\"", preset.as_config_str());
                mono_font_list = mono_font_list.child(
                    div()
                        .id(("mono-font-opt", idx))
                        .cursor_pointer()
                        .w_full()
                        .h(px(28.0))
                        .px_2()
                        .rounded(px(radius::ROW))
                        .when(selected, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_active_item))
                        })
                        .when(!selected, |el| {
                            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.state.appearance.mono_font = preset;
                            app.mono_font_menu_open = false;
                            app.set_config_value("appearance", "mono_font", &lit, cx);
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(preset.font_family())
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(preset.display_name()),
                        )
                        .when(selected, |row| {
                            row.child(lucide_icon(Icon::Check, 12.0, tokens.text_primary))
                        }),
                );
            }

            let mono_font_menu = div()
                .id("mono-font-popover")
                .occlude()
                .absolute()
                .top_full()
                .left_0()
                .mt(px(4.0))
                .w(px(preset_w))
                .p_1()
                .rounded(px(radius::POPOVER))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.popover_bg()))
                .shadow(vec![BoxShadow {
                    color: rgba(0x0000_0052).into(),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(20.0),
                    spread_radius: px(0.0),
                }])
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                    }),
                )
                .child(mono_font_list);

            let mono_font_trigger = div()
                .relative()
                .w(px(preset_w))
                .flex_shrink_0()
                .child(
                    div()
                        .id("mono-font-dropdown-btn")
                        .cursor_pointer()
                        .w_full()
                        .h(px(30.0))
                        .px_2p5()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(if mono_font_open {
                            tokens.surface_active_item
                        } else {
                            tokens.surface_subtle
                        }))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.theme_preset_menu_open = false;
                            app.ui_font_menu_open = false;
                            app.mono_font_menu_open = !app.mono_font_menu_open;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(active_mono_font.font_family())
                                .text_size(px(font_size::TRIGGER))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(active_mono_font.display_name()),
                        )
                        .child(lucide_icon(
                            if mono_font_open {
                                Icon::ChevronUp
                            } else {
                                Icon::ChevronDown
                            },
                            12.5,
                            tokens.text_muted,
                        )),
                )
                .when(mono_font_open, |wrap| {
                    wrap.child(
                        deferred(mono_font_menu.with_animation(
                            "mono-font-enter",
                            Animation::new(dur).with_easing(ease_out_cubic),
                            |el, delta| el.opacity(delta).mt(px(delta * 4.0)),
                        ))
                        .with_priority(2),
                    )
                });

            grouped_card(tokens)
                .child(setting_row(
                    "Interface font",
                    Some("Bundled sans-serif typeface for the UI."),
                    ui_font_trigger,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Code & terminal font",
                    Some("Monospace typeface for code, diffs, and terminal."),
                    mono_font_trigger,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Interface font size",
                    Some("Menus, controls, and conversations."),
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
                    "Monospace font size",
                    Some("Code blocks, diffs, and integrated terminal."),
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
        .child(group_label("Motion", tokens))
        .child(grouped_card(tokens).child(setting_row(
            "Reduced motion",
            Some("Disable panel slides, popup entrances, and slider animations."),
            toggle_switch(("reduced-motion", 0), reduced, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    let next = if reduced { "false" } else { "true" };
                    app.set_config_value("appearance", "reduced_motion", next, cx);
                },
            )),
            tokens,
        )))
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
        .gap_3()
        .child(section_heading(
            "Notifications",
            "Control OS desktop notifications for background tasks and approvals.",
            tokens,
        ))
        .child(group_label("Desktop alerts", tokens))
        .child(
            grouped_card(tokens)
                .child(toggle_row(
                    ("notif-master", 0),
                    "Desktop notifications",
                    "Master switch for all OS toast notifications.",
                    "queue",
                    "notifications_enabled",
                    master,
                    cx,
                ))
                .child(row_divider(tokens))
                .child(toggle_row(
                    ("notif-done", 1),
                    "Background task completed",
                    "Notify when a queued agent task finishes.",
                    "notifications",
                    "task_completed",
                    n.task_completed,
                    cx,
                ))
                .child(row_divider(tokens))
                .child(toggle_row(
                    ("notif-fail", 2),
                    "Background task failed",
                    "Notify when a background task exits with an error.",
                    "notifications",
                    "task_failed",
                    n.task_failed,
                    cx,
                ))
                .child(row_divider(tokens))
                .child(toggle_row(
                    ("notif-perm", 3),
                    "Permission approval required",
                    "Alert when an agent waits for your approval.",
                    "notifications",
                    "approval_required",
                    n.approval_required,
                    cx,
                )),
        )
}

fn render_models_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let theme_mode = app.state.theme_mode;
    let providers = [
        (LlmProviderKind::Anthropic, ProviderBrand::Anthropic),
        (LlmProviderKind::OpenAi, ProviderBrand::OpenAi),
        (LlmProviderKind::Gemini, ProviderBrand::Gemini),
    ];

    let mut keys_card = grouped_card(tokens);

    for (idx, (provider, brand)) in providers.iter().copied().enumerate() {
        if idx > 0 {
            keys_card = keys_card.child(row_divider(tokens));
        }
        let source = settings
            .provider_keys
            .iter()
            .find(|k| k.provider == provider)
            .map_or(ApiKeySource::None, |k| k.source);
        let source_color = match source {
            ApiKeySource::None => tokens.text_muted,
            ApiKeySource::Environment | ApiKeySource::Keychain => tokens.success,
        };
        let brand_color = provider_brand_color(brand, theme_mode);
        let entering = settings
            .api_key_entry
            .as_ref()
            .filter(|e| e.provider == provider);

        keys_card = keys_card.child(
            div()
                .px_4()
                .py_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    div()
                                        .w(px(32.0))
                                        .h(px(32.0))
                                        .rounded(px(radius::TILE))
                                        .bg(ThemeTokens::color(tokens.surface_subtle))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(provider_logo(brand, 15.0, brand_color)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .child(provider_label(provider)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(source_color))
                                                .child(api_key_source_label(source)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    option_pill(
                                        ("set-key", idx),
                                        "Set Key",
                                        entering.is_some(),
                                        tokens,
                                    )
                                    .on_click(cx.listener(
                                        move |app, _ev, _w, cx| {
                                            app.state.settings.begin_api_key_entry(provider);
                                            cx.notify();
                                        },
                                    )),
                                )
                                .when(source != ApiKeySource::None, |row| {
                                    row.child(
                                        div()
                                            .id(("del-key", idx))
                                            .cursor_pointer()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(ThemeTokens::color(
                                                tokens.border_hairline,
                                            ))
                                            .bg(ThemeTokens::color(tokens.bg_canvas))
                                            .hover(|s| {
                                                s.bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                            })
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.danger))
                                            .child(if source == ApiKeySource::Environment {
                                                "Delete stored key"
                                            } else {
                                                "Delete"
                                            })
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                app.state.request_confirmation(
                                                    PendingConfirmation::DeleteProviderApiKey {
                                                        provider,
                                                    },
                                                );
                                                cx.notify();
                                            })),
                                    )
                                }),
                        ),
                )
                .when(source == ApiKeySource::Environment, |card| {
                    card.child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child("The environment variable takes precedence over a stored key."),
                    )
                })
                .when_some(entering, |card, entry| {
                    let masked = entry.masked();
                    let count = entry.char_count();
                    card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id(("api-key-input", idx))
                                    .cursor_text()
                                    .flex_1()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(ThemeTokens::color(tokens.border_hairline))
                                    .bg(ThemeTokens::color(tokens.bg_canvas))
                                    .flex()
                                    .items_center()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(if count == 0 {
                                        tokens.text_muted
                                    } else {
                                        tokens.text_primary
                                    }))
                                    .when(count == 0, |row| {
                                        row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                    })
                                    .child(if count == 0 {
                                        "Type or paste API key (masked)…".to_string()
                                    } else {
                                        format!("{masked} ({count} chars)")
                                    })
                                    .when(count > 0, |row| {
                                        row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                    })
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        app.state.settings.focus = SettingsFocus::ApiKey(provider);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                option_pill(("save-key", idx), "Save", true, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.submit_api_key(cx);
                                    }),
                                ),
                            )
                            .child(
                                option_pill(("cancel-key", idx), "Cancel", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.cancel_api_key_entry();
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                }),
        );
    }

    let llm = &settings.parsed_config.llm;
    let caching = llm.prompt_caching;
    let max_tokens = llm.max_tokens;
    let max_steps = llm.max_steps;
    let model_focused = settings.focus == SettingsFocus::DefaultModel;

    let mut tokens_row = segmented_group(tokens);
    for (idx, val) in [4096u32, 8192, 16384, 32768].iter().copied().enumerate() {
        tokens_row = tokens_row.child(
            segment_pill(
                ("llm-max-tok", idx),
                &val.to_string(),
                max_tokens == val,
                tokens,
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.set_config_value("llm", "max_tokens", &val.to_string(), cx);
            })),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Models & Keys",
            "Keys are stored in the OS keychain and never written to config.toml.",
            tokens,
        ))
        .child(group_label("Provider API keys", tokens))
        .child(keys_card)
        .child(group_label("Native agent defaults", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    "Default model",
                    Some("Used for new sessions on the native backend."),
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("default-model-input")
                                .cursor_text()
                                .w(px(220.0))
                                .h(px(32.0))
                                .px_3()
                                .rounded(px(radius::CONTROL))
                                .when(model_focused, |el| {
                                    el.border_1()
                                        .border_color(ThemeTokens::color(tokens.border_focus))
                                })
                                .bg(ThemeTokens::color(tokens.surface_canvas))
                                .flex()
                                .items_center()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(sanitize_single_line(&settings.default_model_input)),
                                )
                                .when(model_focused, |row| {
                                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                })
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.focus = SettingsFocus::DefaultModel;
                                    cx.notify();
                                })),
                        )
                        .child(
                            option_pill(("save-default-model", 0), "Save", false, tokens)
                                .h(px(32.0))
                                .px_3()
                                .flex()
                                .items_center()
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.apply_default_model_input(cx);
                                })),
                        ),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Prompt caching",
                    Some("Cache repeated system and context prefixes when supported."),
                    toggle_switch(("llm-cache", 0), caching, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if caching { "false" } else { "true" };
                            app.set_config_value("llm", "prompt_caching", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Max output tokens",
                    Some("Upper limit on tokens generated per assistant turn."),
                    tokens_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Max tool loop steps",
                    Some("Maximum sequential tool calls per turn."),
                    stepper_pill(
                        max_steps.to_string(),
                        icon_pill(("llm-steps", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_steps, -5, 5..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value("llm", "max_steps", &next.to_string(), cx);
                            },
                        )),
                        icon_pill(("llm-steps", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_steps, 5, 0..=100) else {
                                    return;
                                };
                                app.set_config_value("llm", "max_steps", &next.to_string(), cx);
                            },
                        )),
                        tokens,
                    ),
                    tokens,
                )),
        )
}

fn render_agents_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let providers = &app.state.left_pane.providers;
    let cfg = &app.state.settings.parsed_config;

    let mut health_card = grouped_card(tokens);
    if providers.is_empty() {
        health_card = health_card.child(
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No health probe results yet."),
        );
    } else {
        for (idx, entry) in providers.iter().enumerate() {
            if idx > 0 {
                health_card = health_card.child(row_divider(tokens));
            }
            let display_name = match (
                entry.backend,
                entry.acp_agent.as_deref(),
                entry.llm_provider,
            ) {
                (BackendKind::Claude, _, _) => "Claude Code".to_string(),
                (BackendKind::Codex, _, _) => "Codex".to_string(),
                (BackendKind::Native, _, Some(provider)) => {
                    format!("Native · {}", provider_label(provider))
                }
                (BackendKind::Native, _, None) => "Native (default model)".to_string(),
                (BackendKind::Acp, Some(acp), _) => format!("ACP · {}", sanitize_single_line(acp)),
                (BackendKind::Acp, None, _) => "ACP".to_string(),
                (BackendKind::Echo, _, _) => "Echo".to_string(),
            };
            let provider_tile = div()
                .w(px(32.0))
                .h(px(32.0))
                .rounded(px(radius::TILE))
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .flex()
                .items_center()
                .justify_center()
                .child(match entry.backend {
                    BackendKind::Claude => {
                        provider_logo(ProviderBrand::ClaudeCode, 15.0, tokens.text_secondary)
                            .into_any_element()
                    }
                    BackendKind::Codex => {
                        provider_logo(ProviderBrand::Codex, 15.0, tokens.text_secondary)
                            .into_any_element()
                    }
                    BackendKind::Acp => {
                        provider_logo(ProviderBrand::Acp, 15.0, tokens.text_secondary)
                            .into_any_element()
                    }
                    BackendKind::Native | BackendKind::Echo => {
                        lucide_icon(Icon::Bot, 15.0, tokens.text_secondary).into_any_element()
                    }
                });
            let is_cli_login_backend = entry.acp_agent.is_none()
                && matches!(entry.backend, BackendKind::Claude | BackendKind::Codex);
            let (status_text, status_bg, status_fg) = if is_cli_login_backend {
                match &entry.status {
                    ProviderHealthStatus::RateLimited { .. } => (
                        format!(
                            "Rate limited · {}",
                            crate::provider_login::cli_sign_in_label(entry)
                        ),
                        tokens.status_warning_bg,
                        tokens.warning,
                    ),
                    ProviderHealthStatus::Unavailable { reason } => (
                        format!("Unavailable: {}", sanitize_single_line(reason)),
                        tokens.status_danger_bg,
                        tokens.danger,
                    ),
                    _ => {
                        let label = crate::provider_login::cli_sign_in_label(entry);
                        let (bg, fg) = match entry.sign_in {
                            Some(zeal_protocol::CliSignIn::SignedIn { .. }) => {
                                (tokens.status_ready_bg, tokens.status_ready_text)
                            }
                            Some(zeal_protocol::CliSignIn::Expired) => {
                                (tokens.status_danger_bg, tokens.danger)
                            }
                            _ => (tokens.status_warning_bg, tokens.warning),
                        };
                        (label.to_string(), bg, fg)
                    }
                }
            } else {
                match &entry.status {
                    ProviderHealthStatus::Ready => (
                        match entry.detail.as_deref() {
                            Some(detail) if entry.llm_provider.is_some() => {
                                format!("Ready ({})", sanitize_single_line(detail))
                            }
                            _ => "Ready".to_string(),
                        },
                        tokens.status_ready_bg,
                        tokens.status_ready_text,
                    ),
                    ProviderHealthStatus::ExecutableFound { .. } => (
                        "Sign-in not verified".to_string(),
                        tokens.status_warning_bg,
                        tokens.warning,
                    ),
                    ProviderHealthStatus::RateLimited { .. } => (
                        "Rate Limited".to_string(),
                        tokens.status_warning_bg,
                        tokens.warning,
                    ),
                    ProviderHealthStatus::Unavailable { reason } => (
                        format!("Unavailable: {}", sanitize_single_line(reason)),
                        tokens.status_danger_bg,
                        tokens.danger,
                    ),
                }
            };
            let entry_backend = entry.backend;
            let entry_sign_in = entry.sign_in;
            let can_expand_login = is_cli_login_backend
                && !matches!(entry.status, ProviderHealthStatus::Unavailable { .. });
            let is_expanded = can_expand_login
                && app
                    .state
                    .provider_login
                    .slot(entry_backend)
                    .is_some_and(|s| s.expanded || s.is_active() || s.confirm_sign_out);
            health_card =
                health_card.child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2p5()
                                        .child(provider_tile)
                                        .child(
                                            div()
                                                .text_size(px(font_size::BASE))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(tokens.text_primary))
                                                .child(display_name),
                                        )
                                        .when_some(entry.cli_version.as_deref(), |row, version| {
                                            row.child(
                                                div()
                                                    .text_size(px(font_size::TRIGGER))
                                                    .text_color(ThemeTokens::color(
                                                        tokens.text_secondary,
                                                    ))
                                                    .child(sanitize_single_line(version)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .px_2p5()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(ThemeTokens::color(status_bg))
                                                .text_size(px(font_size::TRIGGER))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ThemeTokens::color(status_fg))
                                                .truncate()
                                                .child(status_text),
                                        )
                                        .when(can_expand_login, |row| {
                                            row.child(
                                                option_pill(
                                                    ("agents-sign-in-toggle", idx),
                                                    if is_expanded { "Hide" } else { "Account" },
                                                    is_expanded,
                                                    tokens,
                                                )
                                                .tab_index(0)
                                                .border_1()
                                                .border_color(gpui::transparent_black())
                                                .focus(super::provider_login::focus_style(tokens))
                                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                    app.state
                                                        .provider_login
                                                        .toggle_expanded(entry_backend);
                                                    cx.notify();
                                                })),
                                            )
                                        }),
                                ),
                        )
                        .when(is_expanded, |col| {
                            col.child(crate::views::provider_login::render_provider_login_panel(
                                app,
                                entry_backend,
                                entry_sign_in,
                                200 + idx,
                                tokens,
                                cx,
                            ))
                        }),
                );
        }
    }

    let max_conc = cfg.queue.max_concurrent;
    let max_per = cfg.queue.max_per_backend;
    let pre_merge = cfg.review.require_pre_merge_review;
    let fallback_list: Vec<&str> = cfg
        .routing
        .fallback_order
        .iter()
        .map(|b| b.as_str())
        .collect();

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Agents & Orchestration",
            "Live subscription/CLI health, task queue concurrency, and review gates.",
            tokens,
        ))
        .child(provider_availability::render(app, tokens, cx))
        .child(
            div()
                .px_1()
                .pt_2()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Backend & CLI health"),
                )
                .child(
                    option_pill(("agents-health-refresh", 0), "Check Health", false, tokens)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::CheckProviderHealth);
                            cx.notify();
                        })),
                ),
        )
        .child(health_card)
        .child(group_label("Queue & review", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    "Max concurrent tasks",
                    Some("Total parallel agent tasks running across all backends."),
                    stepper_pill(
                        max_conc.to_string(),
                        icon_pill(("q-conc", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_conc, -1, 1..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_concurrent",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("q-conc", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_conc, 1, 0..=8) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_concurrent",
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
                    "Max per backend",
                    Some("Concurrency cap for any single model provider or CLI."),
                    stepper_pill(
                        max_per.to_string(),
                        icon_pill(("q-per", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_per, -1, 1..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_per_backend",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("q-per", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(max_per, 1, 0..=4) else {
                                    return;
                                };
                                app.set_config_value(
                                    "queue",
                                    "max_per_backend",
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
                    "Require pre-merge cross-review",
                    Some("Gate worktree merges behind an automated cross-backend review."),
                    toggle_switch(("pre-merge-rev", 0), pre_merge, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if pre_merge { "false" } else { "true" };
                            app.set_config_value(
                                "review",
                                "require_pre_merge_review",
                                next,
                                cx,
                            );
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(
                    div()
                        .px_4()
                        .py_2p5()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(format!(
                            "Fallback order: {} · ACP default: {} (edit advanced entries in Raw config.toml)",
                            fallback_list.join(" → "),
                            sanitize_single_line(&cfg.acp.default_agent)
                        )),
                ),
        )
}

fn render_skills_hub_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let mono_px = app.state.appearance.mono_px();

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().flex_1().min_w_0().child(section_heading(
            "Skills Hub",
            "Enable/disable discovered skills, inspect SKILL.md, and create or edit global skills.",
            tokens,
        )))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    option_pill(
                        ("new-skill-toggle", 0),
                        if settings.new_skill_open {
                            "Cancel New Skill"
                        } else {
                            "+ New Skill"
                        },
                        settings.new_skill_open,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.settings.new_skill_open = !app.state.settings.new_skill_open;
                        if app.state.settings.new_skill_open {
                            app.state.settings.focus = SettingsFocus::NewSkillName;
                        } else {
                            app.state.settings.focus = SettingsFocus::None;
                        }
                        cx.notify();
                    })),
                )
                .child(
                    option_pill(("skills-refresh", 0), "Refresh", false, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            if let Some(sid) = app.state.active_session_id.clone() {
                                let cmd = app.state.settings.build_refresh_extensions_command(&sid);
                                app.send(cmd);
                                cx.notify();
                            }
                        }),
                    ),
                ),
        );

    let new_skill_panel = settings.new_skill_open.then(|| {
        let form = &settings.new_skill_form;
        let check = form.validate();
        let preview = form.render_markdown();
        setting_card(tokens)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child("Create New Global Skill"),
            )
            .child(
                div()
                    .id("new-skill-name")
                    .cursor_text()
                    .px_3()
                    .py_1p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.bg_canvas))
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(ThemeTokens::color(if form.name.is_empty() {
                        tokens.text_muted
                    } else {
                        tokens.text_primary
                    }))
                    .when(
                        settings.focus == SettingsFocus::NewSkillName && form.name.is_empty(),
                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                    )
                    .child(if form.name.is_empty() {
                        "Skill name (a-z, 0-9, '-', '_')…".to_string()
                    } else {
                        sanitize_single_line(&form.name)
                    })
                    .when(
                        settings.focus == SettingsFocus::NewSkillName && !form.name.is_empty(),
                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.settings.focus = SettingsFocus::NewSkillName;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("new-skill-desc")
                    .cursor_text()
                    .px_3()
                    .py_1p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.bg_canvas))
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(ThemeTokens::color(if form.description.is_empty() {
                        tokens.text_muted
                    } else {
                        tokens.text_primary
                    }))
                    .when(
                        settings.focus == SettingsFocus::NewSkillDescription
                            && form.description.is_empty(),
                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                    )
                    .child(if form.description.is_empty() {
                        "Single-line trigger description…".to_string()
                    } else {
                        sanitize_single_line(&form.description)
                    })
                    .when(
                        settings.focus == SettingsFocus::NewSkillDescription
                            && !form.description.is_empty(),
                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.settings.focus = SettingsFocus::NewSkillDescription;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("new-skill-body")
                    .cursor_text()
                    .min_h(px(72.0))
                    .p_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.bg_code))
                    .font_family(MONO_FONT)
                    .text_size(px(mono_px))
                    .text_color(ThemeTokens::color(if form.body.is_empty() {
                        tokens.text_muted
                    } else {
                        tokens.text_primary
                    }))
                    .children(render_editor_lines(
                        app,
                        &form.body,
                        SettingsFocus::NewSkillBody,
                        "Markdown instructions (Enter for new line)…",
                        cx,
                    ))
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state
                            .settings
                            .focus_editor(SettingsFocus::NewSkillBody, usize::MAX);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(if check.valid {
                        tokens.success
                    } else {
                        tokens.danger
                    }))
                    .child(if check.valid {
                        "Frontmatter valid — ready to create.".to_string()
                    } else {
                        check.errors.join(" ")
                    }),
            )
            .child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_code))
                    .font_family(MONO_FONT)
                    .text_size(px((mono_px - 1.0).max(9.0)))
                    .text_color(ThemeTokens::color(tokens.text_muted))
                    .child(sanitize_untrusted_text(&preview)),
            )
            .child(
                div().flex().justify_end().child(
                    option_pill(
                        ("create-skill-btn", 0),
                        "Create Global Skill",
                        check.valid,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if let Some(cmd) = app.state.settings.build_save_new_skill_command() {
                            app.send(cmd);
                        }
                        cx.notify();
                    })),
                ),
            )
    });

    let mut list_card = setting_card(tokens);
    if app.state.active_session_id.is_none() {
        list_card = list_card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Open or create a session to list discovered workspace and global skills."),
        );
    } else if settings.skills.is_empty() {
        list_card = list_card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No skills discovered yet."),
        );
    } else {
        for (idx, skill) in settings.skills.iter().enumerate() {
            let scope_label = match skill.scope {
                ExtensionScope::Global => "Global",
                ExtensionScope::Plugin => "Plugin",
                ExtensionScope::Project => "Project",
            };
            let (state_label, state_color) = match skill.state {
                SkillState::Active => ("Active", tokens.success),
                SkillState::Disabled => ("Disabled", tokens.text_muted),
                SkillState::Shadowed => ("Shadowed", tokens.text_muted),
                SkillState::Untrusted => ("Untrusted", tokens.warning),
                SkillState::Invalid => ("Invalid", tokens.danger),
            };
            let can_toggle = matches!(skill.state, SkillState::Active | SkillState::Disabled);
            let is_selected = settings.selected_skill_name.as_deref() == Some(skill.name.as_str());
            let skill_clone = skill.clone();
            let skill_name_open = skill.name.clone();
            let approx_tokens = format_compact_number(skill.bytes.div_ceil(4));

            list_card = list_card.child(
                div()
                    .id(("skill-row", idx))
                    .cursor_pointer()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(if is_selected {
                        tokens.accent_soft
                    } else {
                        tokens.bg_surface_elevated
                    }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        let ws = (!app.state.workspace_root.is_empty())
                            .then(|| app.state.workspace_root.clone());
                        if let Some(cmd) = app
                            .state
                            .settings
                            .build_get_skill_content_command(skill_name_open.clone(), ws)
                        {
                            app.send(cmd);
                        }

                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(sanitize_single_line(&skill.name)),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .rounded_sm()
                                            .bg(ThemeTokens::color(tokens.bg_pill))
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(scope_label),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(state_color))
                                            .child(state_label),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(format!("~{approx_tokens} tok")),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .truncate()
                                    .child(sanitize_single_line(
                                        skill.detail.as_deref().unwrap_or(&skill.description),
                                    )),
                            ),
                    )
                    .when(can_toggle, |row| {
                        let is_on = skill.state == SkillState::Active;
                        row.child(
                            toggle_switch(("skill-toggle", idx), is_on, tokens).on_click(
                                cx.listener(move |app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    let sid = app.state.active_session_id.clone();
                                    let ws = (!app.state.workspace_root.is_empty())
                                        .then(|| app.state.workspace_root.clone());
                                    let cmds = app.state.settings.build_toggle_skill_commands(
                                        &skill_clone,
                                        sid.as_deref(),
                                        ws.as_deref(),
                                    );
                                    app.send_commands(cmds);
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            );
        }
    }

    let editor_panel = settings.selected_skill_name.as_ref().map(|name| {
        let scope = settings
            .selected_skill_scope
            .unwrap_or(ExtensionScope::Project);
        let editable = can_edit_skill(scope);
        let check = validate_skill_markdown(Some(name), &settings.skill_editor_text);
        let path_display = settings
            .selected_skill_path
            .as_deref()
            .map(sanitize_single_line)
            .unwrap_or_default();

        setting_card(tokens)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(format!(
                                        "SKILL.md — {} {}",
                                        sanitize_single_line(name),
                                        if editable {
                                            "(Global · Editable)"
                                        } else {
                                            "(Read-only · only global skills can be edited)"
                                        }
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .truncate()
                                    .child(path_display),
                            ),
                    )
                    .when(editable, |row| {
                        row.child(
                            div()
                                .flex()
                                .gap_1()
                                .child(
                                    option_pill(("skill-revert", 0), "Revert", false, tokens)
                                        .on_click(cx.listener(|app, _ev, _w, cx| {
                                            app.state.settings.skill_editor_text =
                                                app.state.settings.skill_editor_original.clone();
                                            app.state.settings.skill_editor_dirty = false;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    option_pill(
                                        ("skill-save", 0),
                                        "Save SKILL.md",
                                        check.valid && settings.skill_editor_dirty,
                                        tokens,
                                    )
                                    .on_click(cx.listener(
                                        |app, _ev, _w, cx| {
                                            if let Some(cmd) = app
                                                .state
                                                .settings
                                                .build_save_selected_skill_command()
                                            {
                                                app.send(cmd);
                                            }
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(if check.valid {
                        tokens.success
                    } else {
                        tokens.danger
                    }))
                    .child(if check.valid {
                        "Valid YAML frontmatter.".to_string()
                    } else {
                        check.errors.join(" ")
                    }),
            )
            .child(
                div()
                    .id("skill-md-editor")
                    .when(editable, |el| el.cursor_text())
                    .min_h(px(140.0))
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .p_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.bg_code))
                    .font_family(MONO_FONT)
                    .text_size(px(mono_px))
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .track_scroll(&app.editor_scroll)
                    .children(render_editor_lines(
                        app,
                        &settings.skill_editor_text,
                        if editable {
                            SettingsFocus::SkillEditor
                        } else {
                            SettingsFocus::None
                        },
                        "",
                        cx,
                    ))
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        if editable {
                            app.state
                                .settings
                                .focus_editor(SettingsFocus::SkillEditor, usize::MAX);
                            cx.notify();
                        }
                    })),
            )
    });

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(header)
        .when_some(new_skill_panel, |el, panel| el.child(panel))
        .child(list_card)
        .when_some(editor_panel, |el, panel| el.child(panel))
}

fn render_plugins_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let linked = app.state.connections.settings_linked_entries();
    let mut card = grouped_card(tokens);
    if linked.is_empty() {
        card = card.child(
            div()
                .px_4()
                .py_5()
                .flex()
                .flex_col()
                .items_center()
                .gap_2p5()
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("No connections yet"),
                )
                .child(
                    div()
                        .id("settings-plugins-browse-empty")
                        .cursor_pointer()
                        .px_3()
                        .py_1p5()
                        .rounded(px(radius::CONTROL))
                        .bg(ThemeTokens::color(tokens.accent))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.bg_canvas))
                        .child(lucide_icon(Icon::Puzzle, 13.0, tokens.bg_canvas))
                        .child("Browse plugins")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.open_connections_hub(crate::connections::HubOrigin::Settings, cx);
                        })),
                ),
        );
    } else {
        for (idx, entry) in linked.iter().enumerate() {
            if idx > 0 {
                card = card.child(row_divider(tokens));
            }
            let key = entry.key.clone();
            let is_global_mcp = entry.source == zeal_protocol::ConnectionSourceKind::GlobalMcp;
            let meta = format!(
                "{} · {}",
                crate::views::connections::source_label(entry.source),
                crate::views::connections::scope_label(entry.scope)
            );
            card = card.child(
                div()
                    .px(px(14.0))
                    .py(px(12.0))
                    .rounded(px(radius::ROW))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(font_size::BASE))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(sanitize_single_line(&entry.name)),
                                    )
                                    .child(crate::views::connections::health_badge(
                                        entry.health,
                                        tokens,
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(meta),
                            ),
                    )
                    .child(
                        div()
                            .id(("settings-plugin-disconnect", idx))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px_2p5()
                            .py_1()
                            .rounded(px(radius::CONTROL))
                            .border_1()
                            .border_color(ThemeTokens::color(tokens.border_hairline))
                            .bg(ThemeTokens::color(tokens.surface_subtle))
                            .hover(|s| s.bg(ThemeTokens::color(tokens.status_danger_bg)))
                            .text_size(px(font_size::TRIGGER))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child("Disconnect")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let confirmation = if is_global_mcp {
                                    crate::connections::HubConfirmation::RemoveGlobalServer {
                                        key: key.clone(),
                                    }
                                } else {
                                    crate::connections::HubConfirmation::DisconnectPlugin {
                                        key: key.clone(),
                                    }
                                };
                                app.open_connections_confirmation(
                                    crate::connections::HubOrigin::Settings,
                                    key.clone(),
                                    confirmation,
                                    cx,
                                );
                            })),
                    ),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap_3()
                .child(div().flex_1().min_w(px(200.0)).child(section_heading(
                    "Plugins & Connections",
                    "Linked plugins and global MCP servers. Browse to discover or connect more.",
                    tokens,
                )))
                .child(
                    div()
                        .id("settings-plugins-browse-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px_3()
                        .py_1p5()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(tokens.border_hairline))
                        .bg(ThemeTokens::color(tokens.surface_subtle))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(font_size::TRIGGER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(lucide_icon(Icon::Puzzle, 13.0, tokens.text_secondary))
                        .child("Browse plugins")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.open_connections_hub(crate::connections::HubOrigin::Settings, cx);
                        })),
                ),
        )
        .child(group_label("Linked connections", tokens))
        .child(card)
        .child(render_github_accounts_section(app, tokens, cx))
}

fn render_github_accounts_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let accounts = &settings.github_accounts;
    let read_len = settings.github_read_token_draft.as_str().chars().count();
    let write_len = settings.github_write_token_draft.as_str().chars().count();
    let repo_draft = settings.github_repo_draft.trim().to_string();
    let account_id = if settings.github_account_id_draft.trim().is_empty() {
        "primary".to_string()
    } else {
        settings.github_account_id_draft.trim().to_string()
    };
    let origin_slug = app
        .state
        .pull_origin
        .as_ref()
        .map(|(owner, repo)| format!("{owner}/{repo}"));

    let mut list_card = grouped_card(tokens);
    if accounts.is_empty() {
        list_card = list_card.child(
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    "No GitHub review accounts configured. Existing PR cards need no new credentials, and chatting is never blocked by GitHub setup.",
                ),
        );
    } else {
        for (idx, account) in accounts.iter().enumerate() {
            if idx > 0 {
                list_card = list_card.child(row_divider(tokens));
            }
            let read_status = if account.read_configured {
                format!(
                    "Read: verified as {}",
                    account.read_login.as_deref().unwrap_or("unknown")
                )
            } else if account.disconnected {
                "Read: signed out".to_string()
            } else {
                "Read: not configured".to_string()
            };
            let write_status = if account.write_configured && account.identity_matched {
                format!(
                    "Write: enabled as {}",
                    account.write_login.as_deref().unwrap_or("unknown")
                )
            } else if account.write_configured {
                "Write: paused (identity mismatch)".to_string()
            } else {
                "Write: disabled".to_string()
            };
            let repos_text = if account.write_repos.is_empty() {
                "No write repositories granted".to_string()
            } else {
                format!("Allowed write repos: {}", account.write_repos.join(", "))
            };
            let aid_disable = account.account_id.clone();
            let aid_forget = account.account_id.clone();
            let aid_grant = account.account_id.clone();
            let aid_revoke = account.account_id.clone();
            let existing_repos = account.write_repos.clone();
            let can_add_repo = !repo_draft.is_empty();
            let repo_to_add = repo_draft.clone();
            let origin_for_btn = origin_slug.clone();
            let repos_for_origin = account.write_repos.clone();
            let aid_origin = account.account_id.clone();

            list_card = list_card.child(
                div()
                    .px(px(14.0))
                    .py(px(12.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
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
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(px(font_size::BASE))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(sanitize_single_line(&account.label)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(format!("{read_status} · {write_status}")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(sanitize_single_line(&repos_text)),
                                    )
                                    .when_some(account.last_error.as_deref(), |col, err| {
                                        col.child(
                                            div()
                                                .text_xs()
                                                .text_color(ThemeTokens::color(tokens.danger))
                                                .child(sanitize_single_line(err)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .when(account.write_configured, |row| {
                                        row.child(
                                            option_pill(
                                                ("gh-disable-write", idx),
                                                "Disable Write",
                                                false,
                                                tokens,
                                            )
                                            .on_click(
                                                cx.listener(move |app, _ev, _w, cx| {
                                                    app.state.settings.github_saving = true;
                                                    app.send(ClientCommand::ForgetGitHubAccount {
                                                        account_id: aid_disable.clone(),
                                                        role: Some(GitHubCredentialRole::Write),
                                                    });
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                    })
                                    .child(
                                        option_pill(
                                            ("gh-forget-account", idx),
                                            "Forget Account",
                                            false,
                                            tokens,
                                        )
                                        .on_click(
                                            cx.listener(move |app, _ev, _w, cx| {
                                                app.state.settings.github_saving = true;
                                                app.send(ClientCommand::ForgetGitHubAccount {
                                                    account_id: aid_forget.clone(),
                                                    role: None,
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .when_some(origin_for_btn, |row, slug| {
                                let lower = slug.to_ascii_lowercase();
                                let already = repos_for_origin.iter().any(|r| r == &lower);
                                if already {
                                    row
                                } else {
                                    let mut next = repos_for_origin.clone();
                                    next.push(lower);
                                    row.child(
                                        option_pill(
                                            ("gh-grant-origin", idx),
                                            &format!("Allow {slug}"),
                                            false,
                                            tokens,
                                        )
                                        .on_click(
                                            cx.listener(move |app, _ev, _w, cx| {
                                                app.state.settings.github_saving = true;
                                                app.send(ClientCommand::SetGitHubWriteRepos {
                                                    account_id: aid_origin.clone(),
                                                    repos: next.clone(),
                                                });
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }
                            })
                            .when(can_add_repo, |row| {
                                let mut next = existing_repos.clone();
                                next.push(repo_to_add);
                                row.child(
                                    option_pill(
                                        ("gh-grant-draft", idx),
                                        "Allow Pasted Repo",
                                        true,
                                        tokens,
                                    )
                                    .on_click(cx.listener(
                                        move |app, _ev, _w, cx| {
                                            app.state.settings.github_saving = true;
                                            app.state.settings.github_repo_draft.clear();
                                            app.send(ClientCommand::SetGitHubWriteRepos {
                                                account_id: aid_grant.clone(),
                                                repos: next.clone(),
                                            });
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .when(!account.write_repos.is_empty(), |row| {
                                row.child(
                                    option_pill(
                                        ("gh-revoke-repos", idx),
                                        "Revoke All Repos",
                                        false,
                                        tokens,
                                    )
                                    .on_click(cx.listener(
                                        move |app, _ev, _w, cx| {
                                            app.state.settings.github_saving = true;
                                            app.send(ClientCommand::SetGitHubWriteRepos {
                                                account_id: aid_revoke.clone(),
                                                repos: Vec::new(),
                                            });
                                            cx.notify();
                                        },
                                    )),
                                )
                            }),
                    ),
            );
        }
    }

    let aid_read = account_id.clone();
    let aid_write = account_id.clone();
    let setup_card = grouped_card(tokens)
        .child(
            div()
                .px(px(14.0))
                .py(px(12.0))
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
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Read-only token (checks, logs, discussion)"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if read_len == 0 {
                                    "Grant: Pull requests (read), Checks (read), Actions (read). Stored outside MCP/LLM keys.".to_string()
                                } else {
                                    format!("Masked draft ready ({read_len} chars)")
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            option_pill(("gh-paste-read", 0), "Paste Token", false, tokens).on_click(
                                cx.listener(|app, _ev, _w, cx| {
                                    if let Some(text) =
                                        cx.read_from_clipboard().and_then(|item| item.text())
                                    {
                                        *app.state.settings.github_read_token_draft.as_mut_string() =
                                            text.trim().to_string();
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                        .when(read_len > 0, |row| {
                            row.child(
                                option_pill(("gh-clear-read", 0), "Clear", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state
                                            .settings
                                            .github_read_token_draft
                                            .as_mut_string()
                                            .clear();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                option_pill(("gh-save-read", 0), "Verify Read", true, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let raw = std::mem::take(
                                            app.state
                                                .settings
                                                .github_read_token_draft
                                                .as_mut_string(),
                                        );
                                        app.state.settings.github_saving = true;
                                        app.send(ClientCommand::ConfigureGitHubAccount {
                                            account_id: aid_read.clone(),
                                            label: Some(aid_read.clone()),
                                            role: GitHubCredentialRole::Read,
                                            token: GitHubTokenInput::new(raw),
                                        });
                                        cx.notify();
                                    }),
                                ),
                            )
                        }),
                ),
        )
        .child(row_divider(tokens))
        .child(
            div()
                .px(px(14.0))
                .py(px(12.0))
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
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Write token (optional, separate credential)"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if write_len == 0 {
                                    "Grant: Pull requests (write) for selected repos only. Must match read identity and use a distinct token.".to_string()
                                } else {
                                    format!("Masked draft ready ({write_len} chars)")
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            option_pill(("gh-paste-write", 0), "Paste Token", false, tokens).on_click(
                                cx.listener(|app, _ev, _w, cx| {
                                    if let Some(text) =
                                        cx.read_from_clipboard().and_then(|item| item.text())
                                    {
                                        *app.state
                                            .settings
                                            .github_write_token_draft
                                            .as_mut_string() = text.trim().to_string();
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                        .when(write_len > 0, |row| {
                            row.child(
                                option_pill(("gh-clear-write", 0), "Clear", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state
                                            .settings
                                            .github_write_token_draft
                                            .as_mut_string()
                                            .clear();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                option_pill(("gh-save-write", 0), "Verify Write", true, tokens)
                                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                                        let raw = std::mem::take(
                                            app.state
                                                .settings
                                                .github_write_token_draft
                                                .as_mut_string(),
                                        );
                                        app.state.settings.github_saving = true;
                                        app.send(ClientCommand::ConfigureGitHubAccount {
                                            account_id: aid_write.clone(),
                                            label: Some(aid_write.clone()),
                                            role: GitHubCredentialRole::Write,
                                            token: GitHubTokenInput::new(raw),
                                        });
                                        cx.notify();
                                    })),
                            )
                        }),
                ),
        )
        .child(row_divider(tokens))
        .child(
            div()
                .px(px(14.0))
                .py(px(12.0))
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
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(font_size::BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Repository write allowlist (owner/repo)"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(if repo_draft.is_empty() {
                                    "Paste owner/repo to grant create, update, or merge on that repository.".to_string()
                                } else {
                                    format!("Ready to allow: {}", sanitize_single_line(&repo_draft))
                                }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            option_pill(("gh-paste-repo", 0), "Paste Repo", false, tokens).on_click(
                                cx.listener(|app, _ev, _w, cx| {
                                    if let Some(text) =
                                        cx.read_from_clipboard().and_then(|item| item.text())
                                    {
                                        app.state.settings.github_repo_draft =
                                            text.trim().to_string();
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                        .when(!repo_draft.is_empty(), |row| {
                            row.child(
                                option_pill(("gh-clear-repo", 0), "Clear", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.github_repo_draft.clear();
                                        cx.notify();
                                    }),
                                ),
                            )
                        }),
                ),
        );

    div()
        .flex()
        .flex_col()
        .gap_2()
        .pt_3()
        .child(group_label("GitHub Review & PR Accounts", tokens))
        .when_some(settings.github_error.as_deref(), |col, err| {
            col.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(radius::ROW))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.danger))
                    .child(sanitize_single_line(err)),
            )
        })
        .child(list_card)
        .child(setup_card)
        .child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    "Stored only in your OS keychain (separate from MCP and LLM provider keys). Project .zeal/config.toml cannot supply hosts, tokens, or write grants. First chat and #95 PR cards work without configuring these credentials.",
                ),
        )
}

fn render_mcp_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let servers = &app.state.settings.mcp_servers;
    let has_session = app.state.active_session_id.is_some();

    let mut card = grouped_card(tokens);
    if servers.is_empty() {
        card = card.child(
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No MCP servers configured or discovered for this session."),
        );
    } else {
        for (idx, srv) in servers.iter().enumerate() {
            if idx > 0 {
                card = card.child(row_divider(tokens));
            }
            let (st_label, st_color) = match srv.state {
                McpServerState::Ready => ("Ready", tokens.success),
                McpServerState::Starting => ("Starting", tokens.accent),
                McpServerState::Stopped => ("Stopped", tokens.text_muted),
                McpServerState::Disabled => ("Disabled", tokens.text_muted),
                McpServerState::Untrusted => ("Untrusted", tokens.warning),
                McpServerState::Failed => ("Failed", tokens.danger),
            };
            let st_text_color = match srv.state {
                McpServerState::Starting => tokens.accent_text,
                _ => st_color,
            };
            let scope_label = match srv.scope {
                ExtensionScope::Global => "Global",
                ExtensionScope::Plugin => "Plugin",
                ExtensionScope::Project => "Project",
            };
            let srv_name = srv.name.clone();
            card = card.child(
                div()
                    .px_4()
                    .py_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .size(px(6.0))
                                            .rounded_full()
                                            .bg(ThemeTokens::color(st_color)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(sanitize_single_line(&srv.name)),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py(px(0.5))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(ThemeTokens::color(
                                                tokens.border_hairline,
                                            ))
                                            .bg(ThemeTokens::color(tokens.bg_canvas))
                                            .text_size(px(10.0))
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(scope_label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ThemeTokens::color(st_text_color))
                                            .child(st_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .truncate()
                                    .child(format!(
                                        "{} · {} tool(s)",
                                        sanitize_single_line(&srv.target),
                                        srv.tools.len()
                                    )),
                            )
                            .when_some(srv.detail.as_deref(), |col, d| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.danger))
                                        .child(sanitize_single_line(d)),
                                )
                            }),
                    )
                    .when(has_session, |row| {
                        row.child(
                            option_pill(("mcp-restart", idx), "Restart", false, tokens).on_click(
                                cx.listener(move |app, _ev, _w, cx| {
                                    if let Some(sid) = app.state.active_session_id.clone() {
                                        app.send(ClientCommand::RestartMcpServer {
                                            session_id: sid,
                                            server: srv_name.clone(),
                                        });
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                    }),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "MCP Servers",
            "Inspect live server status, tools, and restart servers. Add or edit servers in Raw config.toml.",
            tokens,
        ))
        .child(group_label("Configured servers", tokens))
        .child(card)
}

fn render_hooks_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    _cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let trust_desc = match app.state.trust_banner.as_ref() {
        Some(banner) => format!(
            "Workspace {} trust state: {:?}",
            sanitize_single_line(&banner.workspace_root),
            banner.state
        ),
        None => "Workspace trust status has not been reported yet.".to_string(),
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Hooks & Verification Gates",
            "Lifecycle hooks run from ~/.config/zeal/hooks.toml (global) and <repo>/.zeal/hooks.toml (trusted workspaces only).",
            tokens,
        ))
        .child(group_label("Trust & lifecycle", tokens))
        .child(
            grouped_card(tokens)
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Workspace trust gate"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(trust_desc),
                        ),
                )
                .child(row_divider(tokens))
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Supported stages"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("pre_tool, post_edit, pre_merge, on_stop. Edit hooks.toml directly to configure hook commands; project hooks stay inert until hash-pinned workspace trust is granted."),
                        ),
                ),
        )
}

fn render_context_memory_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let cfg = &settings.parsed_config;
    let auto_compact = cfg.context.auto_compact;
    let compact_pct = cfg.context.compact_at_percent;
    let mem_enabled = cfg.memory.enabled;
    let lsp_enabled = cfg.lsp.enabled;
    let repo_map = cfg.repo_map.enabled;
    let mem_focused = settings.focus == SettingsFocus::MemoryFilter;

    let mut mem_card = setting_card(tokens)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Persistent Memory Browser"),
                )
                .child(
                    div()
                        .id("mem-refresh")
                        .cursor_pointer()
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded(px(radius::CONTROL))
                        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(lucide_icon(Icon::RotateCcw, 14.0, tokens.text_secondary))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            if let Some(sid) = app.state.active_session_id.clone() {
                                let cmd = app.state.settings.build_list_memories_command(&sid);
                                app.send(cmd);
                                cx.notify();
                            }
                        })),
                ),
        )
        .child(
            div()
                .id("memory-filter-input")
                .cursor_text()
                .h(px(34.0))
                .px_3()
                .rounded(px(radius::CONTROL))
                .when(mem_focused, |el| {
                    el.border_1()
                        .border_color(ThemeTokens::color(tokens.border_focus))
                })
                .bg(ThemeTokens::color(tokens.surface_canvas))
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(ThemeTokens::color(if settings.memory_filter.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .child(lucide_icon(Icon::Search, 13.0, tokens.text_muted))
                .when(mem_focused && settings.memory_filter.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .child(if settings.memory_filter.is_empty() {
                    "Filter memories (press Enter to search)…".to_string()
                } else {
                    sanitize_single_line(&settings.memory_filter)
                })
                .when(mem_focused && !settings.memory_filter.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.settings.focus = SettingsFocus::MemoryFilter;
                    cx.notify();
                })),
        );

    if settings.memories.is_empty() {
        mem_card = mem_card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No memories found."),
        );
    } else {
        for (idx, mem) in settings.memories.iter().enumerate() {
            let scope_label = match mem.scope {
                MemoryScope::Global => "Global",
                MemoryScope::Workspace => "Workspace",
            };
            let prov_label = match mem.provenance {
                MemoryProvenance::User => "User",
                MemoryProvenance::VerifiedTurn => "Verified",
                MemoryProvenance::ExternalTainted => "External",
            };
            let mem_id_approve = mem.id.clone();
            let mem_id_delete = mem.id.clone();
            mem_card = mem_card.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .child(
                                        div()
                                            .px_1p5()
                                            .rounded_sm()
                                            .bg(ThemeTokens::color(tokens.bg_pill))
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(scope_label),
                                    )
                                    .child(
                                        div()
                                            .text_color(ThemeTokens::color(tokens.text_muted))
                                            .child(prov_label),
                                    )
                                    .child(
                                        div()
                                            .text_color(ThemeTokens::color(if mem.approved {
                                                tokens.success
                                            } else {
                                                tokens.warning
                                            }))
                                            .child(if mem.approved {
                                                "Approved"
                                            } else {
                                                "Pending approval"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .when(!mem.approved, |row| {
                                        row.child(
                                            option_pill(
                                                ("mem-approve", idx),
                                                "Approve",
                                                true,
                                                tokens,
                                            )
                                            .on_click(
                                                cx.listener(move |app, _ev, _w, cx| {
                                                    if let Some(sid) =
                                                        app.state.active_session_id.clone()
                                                    {
                                                        app.send(ClientCommand::ApproveMemory {
                                                            session_id: sid,
                                                            memory_id: mem_id_approve.clone(),
                                                        });
                                                        cx.notify();
                                                    }
                                                }),
                                            ),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(("mem-del", idx))
                                            .cursor_pointer()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .bg(ThemeTokens::color(tokens.bg_pill))
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.danger))
                                            .child("Delete")
                                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                                if let Some(sid) =
                                                    app.state.active_session_id.clone()
                                                {
                                                    app.state.request_confirmation(
                                                        PendingConfirmation::DeleteMemory {
                                                            session_id: sid,
                                                            memory_id: mem_id_delete.clone(),
                                                        },
                                                    );
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(sanitize_untrusted_text(&mem.content)),
                    ),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Context, Memory & LSP",
            "Auto-compaction, repository map, language servers, and persistent memory management.",
            tokens,
        ))
        .child(group_label("Context & intelligence", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    "Auto-compaction",
                    Some("Automatically summarize older turns before hitting the context limit."),
                    toggle_switch(("ctx-compact", 0), auto_compact, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if auto_compact { "false" } else { "true" };
                            app.set_config_value("context", "auto_compact", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Compaction threshold",
                    Some("Trigger auto-compaction when context utilization reaches this level."),
                    stepper_pill(
                        format!("{compact_pct}%"),
                        icon_pill(("ctx-pct", 0), Icon::Minus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(compact_pct, -5, 20..=u64::MAX) else {
                                    return;
                                };
                                app.set_config_value(
                                    "context",
                                    "compact_at_percent",
                                    &next.to_string(),
                                    cx,
                                );
                            },
                        )),
                        icon_pill(("ctx-pct", 1), Icon::Plus, tokens).on_click(cx.listener(
                            move |app, _ev, _w, cx| {
                                let Some(next) = step_value(compact_pct, 5, 0..=90) else {
                                    return;
                                };
                                app.set_config_value(
                                    "context",
                                    "compact_at_percent",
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
                    "Persistent memory",
                    Some("Remember project conventions and user preferences across sessions."),
                    toggle_switch(("mem-enabled", 0), mem_enabled, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if mem_enabled { "false" } else { "true" };
                            app.set_config_value("memory", "enabled", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "Tree-sitter repo map",
                    Some("Index workspace symbols for fast structural code navigation."),
                    toggle_switch(("repo-map", 0), repo_map, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if repo_map { "false" } else { "true" };
                            app.set_config_value("repo_map", "enabled", next, cx);
                        },
                    )),
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    "LSP diagnostics",
                    Some("Surface language server errors and warnings to the agent."),
                    toggle_switch(("lsp-en", 0), lsp_enabled, tokens).on_click(cx.listener(
                        move |app, _ev, _w, cx| {
                            let next = if lsp_enabled { "false" } else { "true" };
                            app.set_config_value("lsp", "enabled", next, cx);
                        },
                    )),
                    tokens,
                )),
        )
        .child(group_label("Memory browser", tokens))
        .child(mem_card)
}

fn render_usage_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let active_days = settings.usage_days;

    let mut range_bar = segmented_group(tokens);
    for (idx, &(days, label)) in PROFILE_RANGES.iter().enumerate() {
        range_bar = range_bar.child(
            segment_pill(("usage-range", idx), label, active_days == days, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    app.state.settings.usage_days = days;
                    app.send(ClientCommand::GetUsage {
                        session_id: None,
                        days: usage_query_days(days),
                    });
                    cx.notify();
                }),
            ),
        );
    }

    let mut table = grouped_card(tokens).child(
        div()
            .px_4()
            .py_2p5()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(range_bar)
            .child(
                div()
                    .flex()
                    .gap_1p5()
                    .child(
                        option_pill(("export-csv", 0), "Copy CSV", false, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                let csv = export_usage_csv(&app.state.settings.usage_rows);
                                cx.write_to_clipboard(ClipboardItem::new_string(csv));
                                app.state.settings.feedback_message = Some(format!(
                                    "Copied {} usage row(s) as CSV to clipboard.",
                                    app.state.settings.usage_rows.len()
                                ));
                                app.state.settings.feedback_is_error = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        option_pill(("export-json", 0), "Copy JSON", false, tokens).on_click(
                            cx.listener(|app, _ev, _w, cx| {
                                let json = export_usage_json(&app.state.settings.usage_rows);
                                cx.write_to_clipboard(ClipboardItem::new_string(json));
                                app.state.settings.feedback_message = Some(format!(
                                    "Copied {} usage row(s) as JSON to clipboard.",
                                    app.state.settings.usage_rows.len()
                                ));
                                app.state.settings.feedback_is_error = false;
                                cx.notify();
                            }),
                        ),
                    ),
            ),
    );

    if settings.usage_rows.is_empty() {
        table = table.child(row_divider(tokens)).child(
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No usage entries recorded in this window."),
        );
    } else {
        for row in &settings.usage_rows {
            let model = row
                .model
                .as_deref()
                .map(sanitize_single_line)
                .unwrap_or_else(|| "default".to_string());
            let total_tok = row
                .input_tokens
                .unwrap_or(0)
                .saturating_add(row.output_tokens.unwrap_or(0));
            table = table.child(row_divider(tokens)).child(
                div()
                    .px_4()
                    .py_2p5()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .truncate()
                            .child(format!("{} · {model}", row.backend.as_str())),
                    )
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(format!(
                                "{} tok · {} turns · {}{}",
                                format_compact_number(total_tok),
                                row.turns,
                                format_cost_micros(row.cost_micros),
                                if row.has_gaps { " (partial)" } else { "" }
                            )),
                    ),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Usage & Export",
            "Inspect local token and cost totals and copy RFC 4180 CSV or JSON directly to your clipboard.",
            tokens,
        ))
        .child(group_label("Token & spend breakdown", tokens))
        .child(table)
}

fn render_data_storage_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let ws = app.state.workspace_root.clone();

    let usage_card = match &settings.disk_usage {
        Some(report) => grouped_card(tokens)
            .child(setting_row(
                "SQLite database",
                Some("Sessions, events, memories, and audit history."),
                div()
                    .font_family(MONO_FONT)
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(format_bytes(report.db_bytes)),
                tokens,
            ))
            .child(row_divider(tokens))
            .child(setting_row(
                "Shadow Git checkpoints",
                Some("Local workspace snapshots for instant rewind."),
                div()
                    .font_family(MONO_FONT)
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(format_bytes(report.shadow_bytes)),
                tokens,
            ))
            .child(row_divider(tokens))
            .child(setting_row(
                "Managed worktrees",
                Some("Active and retained isolated Git worktrees."),
                div()
                    .font_family(MONO_FONT)
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(report.worktree_count.to_string()),
                tokens,
            )),
        None => grouped_card(tokens).child(
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Loading storage usage…"),
        ),
    };

    let ws_for_cleanup = ws.clone();
    let cleanup_card = grouped_card(tokens)
        .child(setting_row(
            "Orphan worktree cleanup",
            Some("Removes clean, unused Zeal worktrees; dirty or active worktrees are preserved."),
            div()
                .id("cleanup-worktrees-btn")
                .cursor_pointer()
                .px_3()
                .py_1()
                .rounded_lg()
                .border_1()
                .border_color(ThemeTokens::color(tokens.danger))
                .bg(ThemeTokens::color(tokens.bg_canvas))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(tokens.danger))
                .child("Clean Up")
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    if !ws_for_cleanup.is_empty() {
                        app.state.request_confirmation(
                            PendingConfirmation::CleanupOrphanWorktrees {
                                workspace_root: ws_for_cleanup.clone(),
                            },
                        );
                        cx.notify();
                    }
                })),
            tokens,
        ))
        .when_some(settings.last_cleanup.as_ref(), |card, (removed, kept)| {
            let mut result = div().px_4().py_3().flex().flex_col().gap_1p5().child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(format!(
                        "Last cleanup: {removed} removed, {} kept",
                        kept.len()
                    )),
            );
            for wt in kept {
                result = result.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .bg(ThemeTokens::color(tokens.bg_canvas))
                        .text_xs()
                        .font_family(MONO_FONT)
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!(
                            "{}: {}",
                            sanitize_single_line(&wt.worktree_id),
                            sanitize_single_line(&wt.reason)
                        )),
                );
            }
            card.child(row_divider(tokens)).child(result)
        });

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Data & Storage",
            "Inspect SQLite, shadow checkpoints, and safely clean up orphaned worktrees.",
            tokens,
        ))
        .child(
            div()
                .px_1()
                .pt_2()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Local storage footprint"),
                )
                .child(
                    option_pill(("storage-refresh", 0), "Refresh", false, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            let ws = app.state.workspace_root.clone();
                            if !ws.is_empty() {
                                let cmd = app.state.settings.build_disk_usage_command(&ws);
                                app.send(cmd);
                                cx.notify();
                            }
                        }),
                    ),
                ),
        )
        .child(usage_card)
        .child(group_label("Maintenance", tokens))
        .child(cleanup_card)
}

/// The lines of a multi-line editor, with the cursor if `focus` has it. A click on a line
/// moves the cursor there, except in a text that nobody edits (`SettingsFocus::None`).
fn render_editor_lines(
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
