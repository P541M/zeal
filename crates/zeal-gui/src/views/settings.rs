//! Full GPUI Settings overlay (`Ctrl/Cmd+,`) with 16-section left navigation rail,
//! live Appearance controls, masked Keychain API key entry, Skills Hub (`SKILL.md`
//! viewer/editor + New Skill wizard), Audit Log, Memory Browser, Usage export,
//! Data & Storage cleanup, and comment-preserving raw `config.toml` editor.

use crate::actions::{PendingConfirmation, sanitize_single_line, sanitize_untrusted_text};
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::{
    PROFILE_RANGES, SettingsFocus, SettingsSection, api_key_source_label, can_edit_skill,
    editor_lines, export_usage_csv, export_usage_json, format_bytes, format_compact_number,
    format_cost_micros, provider_label, step_value, usage_query_days, validate_skill_markdown,
};
use crate::shortcuts::ShortcutAction;
use crate::theme::{SurfaceStyle, ThemePreference, ThemeTokens, UiDensity, parse_hex_rgb};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar, profile};
use gpui::{
    Animation, AnimationExt, ClipboardItem, Context, FontWeight, IntoElement, ParentElement,
    Styled, div, prelude::*, px,
};
use zeal_protocol::{
    ApiKeySource, AutonomyMode, ClientCommand, ExtensionScope, LlmProviderKind, McpServerState,
    MemoryProvenance, MemoryScope, PermissionDecision, ProviderHealthStatus, SandboxMode,
    SkillState,
};

const ACCENT_PRESETS: [(&str, &str, u32); 6] = [
    ("Default", "", 0xFFB380FF),
    ("Teal", "#4cc09d", 0x4CC09DFF),
    ("Blue", "#4c8bf5", 0x4C8BF5FF),
    ("Amber", "#e0a243", 0xE0A243FF),
    ("Coral", "#e86a60", 0xE86A60FF),
    ("Violet", "#9b72f2", 0x9B72F2FF),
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
        SettingsSection::DataStorage => Icon::HardDrive,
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

    let search_box = div()
        .id("settings-section-search")
        .cursor_text()
        .mx_2p5()
        .mb_1p5()
        .px_2p5()
        .py_1p5()
        .rounded_xl()
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.bg_canvas))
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
        .px_2p5()
        .pb_2()
        .flex()
        .flex_col()
        .gap_0p5();

    for (idx, section) in matching_sections.iter().copied().enumerate() {
        let selected = !settings.raw_editor_open && settings.section == section;
        let icon_color = if selected {
            tokens.accent
        } else {
            tokens.text_muted
        };
        rail_list = rail_list.child(
            div()
                .id(("settings-nav", idx))
                .cursor_pointer()
                .px_2p5()
                .py(px(if compact { 5.0 } else { 7.0 }))
                .rounded_xl()
                .flex()
                .items_center()
                .gap_2p5()
                .text_xs()
                .when(selected, |el| el.bg(ThemeTokens::color(tokens.accent_soft)))
                .text_color(ThemeTokens::color(if selected {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                .child(lucide_icon(section_icon(section), 14.0, icon_color))
                .child(div().min_w_0().truncate().child(section.label()))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.select_settings_section(section, cx);
                })),
        );
    }

    if show_raw_match {
        let selected = settings.raw_editor_open;
        rail_list = rail_list.child(
            div()
                .id("settings-nav-raw-match")
                .cursor_pointer()
                .px_2p5()
                .py(px(if compact { 5.0 } else { 7.0 }))
                .rounded_xl()
                .flex()
                .items_center()
                .gap_2p5()
                .text_xs()
                .when(selected, |el| el.bg(ThemeTokens::color(tokens.accent_soft)))
                .text_color(ThemeTokens::color(if selected {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                .child(lucide_icon(
                    Icon::FileText,
                    14.0,
                    if selected {
                        tokens.accent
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
        .w(px(210.0))
        .min_h_0()
        .mb_2p5()
        .pt_1()
        .flex()
        .flex_col()
        .child(search_box)
        .child(rail_list);

    let body_content = if settings.raw_editor_open {
        render_raw_toml_editor(app, tokens, cx).into_any_element()
    } else {
        match settings.section {
            SettingsSection::Profile => {
                profile::render_profile_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::General => render_general_section(app, tokens, cx).into_any_element(),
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
                render_permissions_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::Hooks => render_hooks_section(app, tokens, cx).into_any_element(),
            SettingsSection::ContextMemory => {
                render_context_memory_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::BrowserPreview => {
                render_browser_placeholder(tokens).into_any_element()
            }
            SettingsSection::Usage => render_usage_section(app, tokens, cx).into_any_element(),
            SettingsSection::Keybindings => {
                render_keybindings_section(app, tokens, cx).into_any_element()
            }
            SettingsSection::DataStorage => {
                render_data_storage_section(app, tokens, cx).into_any_element()
            }
        }
    };

    let any_saving = settings.saving_config
        || settings.saving_skill
        || settings.saving_api_key
        || settings.cleaning_worktrees;

    let dur = popup_duration(app.state.appearance.reduced_motion);

    div()
        .id("settings-backdrop")
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(ThemeTokens::color(0x00000077))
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
                .w_full()
                .max_w(px(1060.0))
                .h_full()
                .max_h(px(720.0))
                .rounded_2xl()
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .bg(ThemeTokens::color(tokens.bg_surface))
                .shadow_lg()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_click(cx.listener(|_app, _ev, _w, cx| {
                    cx.stop_propagation();
                }))
                // Top modal header
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_5()
                        .py_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child("Settings"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_muted))
                                        .child("/"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(if settings.raw_editor_open {
                                            "Raw config.toml"
                                        } else {
                                            settings.section.label()
                                        }),
                                )
                                .when(any_saving, |row| {
                                    row.child(
                                        div()
                                            .ml_1()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(ThemeTokens::color(tokens.accent_soft))
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.accent))
                                            .child("Saving…"),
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
                                        .id("toggle-raw-toml-btn")
                                        .cursor_pointer()
                                        .px_2p5()
                                        .py_1()
                                        .rounded_xl()
                                        .bg(ThemeTokens::color(if settings.raw_editor_open {
                                            tokens.accent_soft
                                        } else {
                                            tokens.bg_surface_elevated
                                        }))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(
                                            if settings.raw_editor_open {
                                                tokens.accent
                                            } else {
                                                tokens.text_secondary
                                            },
                                        ))
                                        .child(lucide_icon(
                                            Icon::FileText,
                                            13.0,
                                            if settings.raw_editor_open {
                                                tokens.accent
                                            } else {
                                                tokens.text_muted
                                            },
                                        ))
                                        .child(if settings.raw_editor_open {
                                            "Back to Controls"
                                        } else {
                                            "config.toml"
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
                                )
                                .child(
                                    div()
                                        .id("close-settings-btn")
                                        .cursor_pointer()
                                        .w(px(28.0))
                                        .h(px(28.0))
                                        .rounded_full()
                                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(lucide_icon(Icon::X, 14.0, tokens.text_secondary))
                                        .on_click(cx.listener(|app, _ev, _w, cx| {
                                            app.request_close_settings(cx);
                                        })),
                                ),
                        ),
                )
                // Restart-required banner
                .when(!settings.restart_required.is_empty(), |el| {
                    let keys = sanitize_single_line(&settings.restart_required.join(", "));
                    el.child(
                        div()
                            .mx_3()
                            .mb_1p5()
                            .rounded_lg()
                            .px_3()
                            .py_1p5()
                            .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.warning))
                            .child(format!("Takes effect after restarting Zeal: {keys}")),
                    )
                })
                .when_some(settings.config_problem.as_deref(), |el, problem| {
                    el.child(
                        div()
                            .mx_3()
                            .mb_1p5()
                            .rounded_lg()
                            .px_3()
                            .py_1p5()
                            .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.danger))
                            .child(format!("config.toml: {}", sanitize_single_line(problem))),
                    )
                })
                // Feedback banner
                .when_some(settings.feedback_message.clone(), |el, msg| {
                    let is_err = settings.feedback_is_error;
                    el.child(
                        div()
                            .mx_3()
                            .mb_1p5()
                            .rounded_lg()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_1p5()
                            .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                            .text_xs()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(ThemeTokens::color(if is_err {
                                        tokens.danger
                                    } else {
                                        tokens.accent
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
                // Split body: nav rail + active content
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .flex_row()
                        .child(rail)
                        .child(
                            div()
                                .id("settings-content-scroll")
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .mr_2p5()
                                .mb_2p5()
                                .rounded_2xl()
                                .bg(ThemeTokens::color(tokens.bg_canvas))
                                .overflow_y_scroll()
                                .p_6()
                                .child(body_content),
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

fn section_heading(title: &str, subtitle: &str, tokens: &ThemeTokens) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .pb_2()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child(subtitle.to_string()),
        )
}

fn setting_card(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w_full()
        .p_4()
        .rounded_2xl()
        .bg(ThemeTokens::color(tokens.bg_surface))
        .flex()
        .flex_col()
        .gap_3()
}

fn segmented_group(tokens: &ThemeTokens) -> gpui::Div {
    div()
        .p_0p5()
        .rounded_xl()
        .bg(ThemeTokens::color(tokens.bg_canvas))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_0p5()
}

fn segment_pill(
    id: (&'static str, usize),
    label: &str,
    active: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px_2p5()
        .py_1()
        .rounded_lg()
        .text_xs()
        .when(active, |el| el.bg(ThemeTokens::color(tokens.accent)))
        .when(!active, |el| {
            el.hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
        })
        .text_color(ThemeTokens::color(if active {
            tokens.bg_canvas
        } else {
            tokens.text_secondary
        }))
        .child(label.to_string())
}

fn icon_pill(
    id: (&'static str, usize),
    icon: Icon,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .w(px(28.0))
        .h(px(28.0))
        .rounded_lg()
        .flex()
        .items_center()
        .justify_center()
        .bg(ThemeTokens::color(tokens.bg_canvas))
        .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
        .child(lucide_icon(icon, 13.0, tokens.text_secondary))
}

fn option_pill(
    id: (&'static str, usize),
    label: &str,
    active: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px_2p5()
        .py_1()
        .rounded_lg()
        .text_xs()
        .bg(ThemeTokens::color(if active {
            tokens.accent
        } else {
            tokens.bg_canvas
        }))
        .when(!active, |el| {
            el.hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
        })
        .text_color(ThemeTokens::color(if active {
            tokens.bg_canvas
        } else {
            tokens.text_secondary
        }))
        .child(label.to_string())
}

fn render_general_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let cfg = &app.state.settings.parsed_config;
    let levels = ["error", "warn", "info", "debug", "trace"];
    let mut level_row = segmented_group(tokens);
    for (idx, level) in levels.iter().enumerate() {
        let active = cfg.logging.level.eq_ignore_ascii_case(level);
        let lit = format!("\"{level}\"");
        level_row = level_row.child(
            segment_pill(("log-level", idx), level, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("logging", "level", &lit, cx);
                },
            )),
        );
    }

    let idle_presets: [(&str, Option<u64>); 4] = [
        ("Off", None),
        ("5m (300s)", Some(300)),
        ("15m (900s)", Some(900)),
        ("30m (1800s)", Some(1800)),
    ];
    let mut idle_row = segmented_group(tokens);
    for (idx, (label, secs)) in idle_presets.iter().copied().enumerate() {
        let active = cfg.daemon.idle_shutdown_secs == secs;
        idle_row = idle_row.child(
            segment_pill(("daemon-idle", idx), label, active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| match secs {
                    Some(v) => {
                        app.set_config_value("daemon", "idle_shutdown_secs", &v.to_string(), cx)
                    }
                    None => app.remove_config_key("daemon", "idle_shutdown_secs", cx),
                },
            )),
        );
    }

    let cp_enabled = cfg.checkpoints.enabled;
    let cp_mb = cfg.checkpoints.max_file_mb;

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "General",
            "Daemon lifecycle, logging, and shadow checkpoint defaults.",
            tokens,
        ))
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Log Level (takes effect on restart)"),
                )
                .child(level_row),
        )
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Daemon Idle Shutdown (takes effect on restart)"),
                )
                .child(idle_row),
        )
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Shadow Git Checkpoints"),
                        )
                        .child(
                            option_pill(
                                ("cp-enabled", 0),
                                if cp_enabled { "Enabled" } else { "Disabled" },
                                cp_enabled,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let next = if cp_enabled { "false" } else { "true" };
                                    app.set_config_value("checkpoints", "enabled", next, cx);
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(format!("Max checkpointed file size: {cp_mb} MiB")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(icon_pill(("cp-mb", 0), Icon::Minus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(cp_mb, -1, 1..=u64::MAX) else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "checkpoints",
                                            "max_file_mb",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(icon_pill(("cp-mb", 1), Icon::Plus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(cp_mb, 1, 0..=100) else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "checkpoints",
                                            "max_file_mb",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                ),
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

    let mut accent_row = div().flex().flex_wrap().items_center().gap_2();
    for (idx, (label, hex, swatch)) in ACCENT_PRESETS.iter().enumerate() {
        let active = appearance.accent_color.eq_ignore_ascii_case(hex);
        let lit = format!("\"{hex}\"");
        accent_row = accent_row.child(
            div()
                .id(("app-accent", idx))
                .cursor_pointer()
                .px_2p5()
                .py_1p5()
                .rounded_xl()
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .bg(ThemeTokens::color(if active {
                    tokens.accent_soft
                } else {
                    tokens.bg_canvas
                }))
                .when(!active, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                })
                .text_color(ThemeTokens::color(if active {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                }))
                .child(
                    div()
                        .w(px(10.0))
                        .h(px(10.0))
                        .rounded_full()
                        .bg(ThemeTokens::color(*swatch)),
                )
                .child(*label)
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

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Appearance",
            "Live theme, window surface, accent color, typography, density, and motion.",
            tokens,
        ))
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Theme Mode"),
                        )
                        .child(theme_row),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Window Surface"),
                        )
                        .child(surface_row),
                ),
        )
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Accent Color"),
                )
                .child(accent_row)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("accent-hex-input")
                                .cursor_text()
                                .w(px(210.0))
                                .px_3()
                                .py_1p5()
                                .rounded_xl()
                                .border_1()
                                .border_color(ThemeTokens::color(if !accent_valid {
                                    tokens.danger
                                } else {
                                    tokens.border_hairline
                                }))
                                .bg(ThemeTokens::color(tokens.bg_canvas))
                                .flex()
                                .items_center()
                                .text_xs()
                                .text_color(ThemeTokens::color(if accent_input.is_empty() {
                                    tokens.text_muted
                                } else {
                                    tokens.text_primary
                                }))
                                .when(accent_focused && accent_input.is_empty(), |row| {
                                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                })
                                .child(if accent_input.is_empty() {
                                    "#rrggbb (empty = default)".to_string()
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
                            option_pill(("accent-apply", 0), "Apply", false, tokens).on_click(
                                cx.listener(|app, _ev, _w, cx| {
                                    app.apply_accent_input(cx);
                                }),
                            ),
                        ),
                ),
        )
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("UI Font Size: {ui_sz} px")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(icon_pill(("ui-fs", 0), Icon::Minus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(ui_sz, -1, 8..=u64::MAX) else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "appearance",
                                            "ui_font_size",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(icon_pill(("ui-fs", 1), Icon::Plus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(ui_sz, 1, 0..=32) else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "appearance",
                                            "ui_font_size",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("Monospace Font Size: {mono_sz} px")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(icon_pill(("mono-fs", 0), Icon::Minus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(mono_sz, -1, 8..=u64::MAX)
                                        else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "appearance",
                                            "mono_font_size",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(icon_pill(("mono-fs", 1), Icon::Plus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(mono_sz, 1, 0..=32) else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "appearance",
                                            "mono_font_size",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("UI Density"),
                        )
                        .child(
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
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Reduced Motion"),
                        )
                        .child(
                            option_pill(
                                ("reduced-motion", 0),
                                if reduced { "On" } else { "Off" },
                                reduced,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let next = if reduced { "false" } else { "true" };
                                    app.set_config_value("appearance", "reduced_motion", next, cx);
                                },
                            )),
                        ),
                ),
        )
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
                      table: &'static str,
                      key: &'static str,
                      value: bool,
                      cx: &mut Context<ZealGuiApp>| {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(label),
            )
            .child(
                option_pill(id, if value { "On" } else { "Off" }, value, tokens).on_click(
                    cx.listener(move |app, _ev, _w, cx| {
                        let next = if value { "false" } else { "true" };
                        app.set_config_value(table, key, next, cx);
                    }),
                ),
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
        .child(
            setting_card(tokens)
                .child(toggle_row(
                    ("notif-master", 0),
                    "Desktop Notifications Master Switch",
                    "queue",
                    "notifications_enabled",
                    master,
                    cx,
                ))
                .child(toggle_row(
                    ("notif-done", 1),
                    "Background Task Completed",
                    "notifications",
                    "task_completed",
                    n.task_completed,
                    cx,
                ))
                .child(toggle_row(
                    ("notif-fail", 2),
                    "Background Task Failed",
                    "notifications",
                    "task_failed",
                    n.task_failed,
                    cx,
                ))
                .child(toggle_row(
                    ("notif-perm", 3),
                    "Permission Approval Required",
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
    let providers = [
        LlmProviderKind::Anthropic,
        LlmProviderKind::OpenAi,
        LlmProviderKind::Gemini,
    ];

    let mut keys_card = setting_card(tokens).child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child("Provider API Keys (OS Keychain)"),
    );

    for (idx, provider) in providers.iter().copied().enumerate() {
        let source = settings
            .provider_keys
            .iter()
            .find(|k| k.provider == provider)
            .map_or(ApiKeySource::None, |k| k.source);
        let source_color = match source {
            ApiKeySource::None => tokens.text_muted,
            ApiKeySource::Environment | ApiKeySource::Keychain => tokens.success,
        };
        let entering = settings
            .api_key_entry
            .as_ref()
            .filter(|e| e.provider == provider);

        keys_card = keys_card.child(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_2()
                .rounded_md()
                .bg(ThemeTokens::color(tokens.bg_surface_elevated))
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
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(provider_label(provider)),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(ThemeTokens::color(tokens.bg_pill))
                                        .text_xs()
                                        .text_color(ThemeTokens::color(source_color))
                                        .child(api_key_source_label(source)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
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
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .bg(ThemeTokens::color(tokens.bg_pill))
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
                            .child("The environment variable wins over a stored key."),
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
                                    .flex_1()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_xl()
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
                                    }),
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

    let mut tokens_row = div().flex().gap_1();
    for (idx, val) in [4096u32, 8192, 16384, 32768].iter().copied().enumerate() {
        tokens_row = tokens_row.child(
            option_pill(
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
            "Models & Providers",
            "Keys are stored in the OS keychain and never written to config.toml.",
            tokens,
        ))
        .child(keys_card)
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Native Agent Defaults"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("default-model-input")
                                .cursor_text()
                                .flex_1()
                                .px_3()
                                .py_1p5()
                                .rounded_xl()
                                .border_1()
                                .border_color(ThemeTokens::color(tokens.border_hairline))
                                .bg(ThemeTokens::color(tokens.bg_canvas))
                                .flex()
                                .items_center()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(sanitize_single_line(&settings.default_model_input))
                                .when(model_focused, |row| {
                                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                                })
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.settings.focus = SettingsFocus::DefaultModel;
                                    cx.notify();
                                })),
                        )
                        .child(
                            option_pill(("save-default-model", 0), "Save Model", false, tokens)
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.apply_default_model_input(cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Prompt Caching"),
                        )
                        .child(
                            option_pill(
                                ("llm-cache", 0),
                                if caching { "On" } else { "Off" },
                                caching,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let next = if caching { "false" } else { "true" };
                                    app.set_config_value("llm", "prompt_caching", next, cx);
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Max Output Tokens"),
                        )
                        .child(tokens_row),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("Max Tool Loop Steps: {max_steps}")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(icon_pill(("llm-steps", 0), Icon::Minus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(max_steps, -5, 5..=u64::MAX)
                                        else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "llm",
                                            "max_steps",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(icon_pill(("llm-steps", 1), Icon::Plus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(max_steps, 5, 0..=100) else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "llm",
                                            "max_steps",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                ),
        )
}

fn render_agents_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let providers = &app.state.left_pane.providers;
    let cfg = &app.state.settings.parsed_config;

    let mut health_card = setting_card(tokens).child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child("Backend & CLI Health"),
            )
            .child(
                option_pill(("agents-health-refresh", 0), "Check Health", false, tokens).on_click(
                    cx.listener(|app, _ev, _w, cx| {
                        app.send(ClientCommand::CheckProviderHealth);
                        cx.notify();
                    }),
                ),
            ),
    );

    if providers.is_empty() {
        health_card = health_card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No health probe results yet."),
        );
    } else {
        for entry in providers {
            let name = match entry.acp_agent.as_deref() {
                Some(acp) => format!("{}:{}", entry.backend.as_str(), sanitize_single_line(acp)),
                None => entry.backend.as_str().to_string(),
            };
            let (status_text, color) = match &entry.status {
                ProviderHealthStatus::Ready => ("Ready".to_string(), tokens.success),
                ProviderHealthStatus::RateLimited { .. } => {
                    ("Rate Limited".to_string(), tokens.warning)
                }
                ProviderHealthStatus::Unavailable { reason } => (
                    format!("Unavailable: {}", sanitize_single_line(reason)),
                    tokens.danger,
                ),
            };
            health_card = health_card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(name),
                    )
                    .child(
                        div()
                            .text_color(ThemeTokens::color(color))
                            .truncate()
                            .child(status_text),
                    ),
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
        .child(health_card)
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("Max Concurrent Tasks: {max_conc}")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(icon_pill(("q-conc", 0), Icon::Minus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(max_conc, -1, 1..=u64::MAX) else { return; };
                                        app.set_config_value(
                                            "queue",
                                            "max_concurrent",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(icon_pill(("q-conc", 1), Icon::Plus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(max_conc, 1, 0..=8) else { return; };
                                        app.set_config_value(
                                            "queue",
                                            "max_concurrent",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("Max Per Backend: {max_per}")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(icon_pill(("q-per", 0), Icon::Minus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(max_per, -1, 1..=u64::MAX) else { return; };
                                        app.set_config_value(
                                            "queue",
                                            "max_per_backend",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(icon_pill(("q-per", 1), Icon::Plus, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(max_per, 1, 0..=4) else { return; };
                                        app.set_config_value(
                                            "queue",
                                            "max_per_backend",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Require Pre-Merge Cross-Review"),
                        )
                        .child(
                            option_pill(
                                ("pre-merge-rev", 0),
                                if pre_merge { "Required" } else { "Optional" },
                                pre_merge,
                                tokens,
                            )
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let next = if pre_merge { "false" } else { "true" };
                                app.set_config_value(
                                    "review",
                                    "require_pre_merge_review",
                                    next,
                                    cx,
                                );
                            })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(format!(
                            "Fallback order: {} · ACP default: {} (edit advanced agent entries in Raw config.toml)",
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
                            option_pill(
                                ("skill-toggle", idx),
                                if is_on { "On" } else { "Off" },
                                is_on,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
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
                                },
                            )),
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
    let plugins = &app.state.settings.plugins;
    let mut card = setting_card(tokens);
    if plugins.is_empty() {
        card = card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No plugins reported for this session."),
        );
    } else {
        for (idx, plugin) in plugins.iter().enumerate() {
            let pid = plugin.id.clone();
            let enabled = plugin.enabled;
            let mentions = if plugin.mentions.is_empty() {
                "no mentions".to_string()
            } else {
                plugin.mentions.join(", ")
            };
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(format!(
                                        "{} ({})",
                                        sanitize_single_line(&plugin.name),
                                        sanitize_single_line(&plugin.id)
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_muted))
                                    .child(sanitize_single_line(&mentions)),
                            )
                            .when_some(plugin.error.as_deref(), |col, err| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.danger))
                                        .child(sanitize_single_line(err)),
                                )
                            }),
                    )
                    .child(
                        option_pill(
                            ("plugin-toggle", idx),
                            if enabled { "Enabled" } else { "Disabled" },
                            enabled,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            let table = format!("plugins.{pid}");
                            let next = if enabled { "false" } else { "true" };
                            app.set_config_value(&table, "enabled", next, cx);
                        })),
                    ),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Plugins & Connections",
            "Toggle installed plugin bundles; configure URLs and bearer refs in Raw config.toml.",
            tokens,
        ))
        .child(card)
}

fn render_mcp_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let servers = &app.state.settings.mcp_servers;
    let has_session = app.state.active_session_id.is_some();

    let mut card = setting_card(tokens);
    if servers.is_empty() {
        card = card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No MCP servers configured or discovered for this session."),
        );
    } else {
        for (idx, srv) in servers.iter().enumerate() {
            let (st_label, st_color) = match srv.state {
                McpServerState::Ready => ("Ready", tokens.success),
                McpServerState::Starting => ("Starting", tokens.accent),
                McpServerState::Stopped => ("Stopped", tokens.text_muted),
                McpServerState::Disabled => ("Disabled", tokens.text_muted),
                McpServerState::Untrusted => ("Untrusted", tokens.warning),
                McpServerState::Failed => ("Failed", tokens.danger),
            };
            let scope_label = match srv.scope {
                ExtensionScope::Global => "Global",
                ExtensionScope::Plugin => "Plugin",
                ExtensionScope::Project => "Project",
            };
            let srv_name = srv.name.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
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
                                            .child(sanitize_single_line(&srv.name)),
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
                                            .text_color(ThemeTokens::color(st_color))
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
        .child(card)
}

fn render_permissions_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let cfg = &settings.parsed_config;

    let mut mode_row = div().flex().flex_wrap().gap_1();
    for (idx, (label, val, is_active)) in [
        (
            "Plan",
            "{ type = \"plan\" }",
            cfg.permissions.default_mode == AutonomyMode::Plan,
        ),
        (
            "Supervised",
            "{ type = \"supervised\" }",
            cfg.permissions.default_mode == AutonomyMode::Supervised,
        ),
        (
            "Auto-Workspace",
            "{ type = \"auto_workspace\" }",
            cfg.permissions.default_mode == AutonomyMode::AutoWorkspace,
        ),
        (
            "YOLO",
            "{ type = \"yolo\" }",
            cfg.permissions.default_mode == AutonomyMode::Yolo,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        mode_row = mode_row.child(
            option_pill(("perm-mode", idx), label, is_active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("permissions", "default_mode", val, cx);
                },
            )),
        );
    }

    let mut sandbox_row = div().flex().gap_1();
    for (idx, (label, val, is_active)) in [
        ("Off", "\"off\"", cfg.sandbox.mode == SandboxMode::Off),
        (
            "Workspace Write",
            "\"workspace_write\"",
            cfg.sandbox.mode == SandboxMode::WorkspaceWrite,
        ),
        (
            "Read Only",
            "\"read_only\"",
            cfg.sandbox.mode == SandboxMode::ReadOnly,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        sandbox_row = sandbox_row.child(
            option_pill(("sb-mode", idx), label, is_active, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.set_config_value("sandbox", "mode", val, cx);
                },
            )),
        );
    }

    let allow_net = cfg.sandbox.allow_network;
    let filter_lower = settings.audit_filter.trim().to_lowercase();
    let audit_focused = settings.focus == SettingsFocus::AuditFilter;

    let mut audit_card = setting_card(tokens)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Permission Audit Log"),
                )
                .child(
                    option_pill(("audit-refresh", 0), "Refresh", false, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            app.send(ClientCommand::GetAuditLog {
                                session_id: None,
                                limit: 100,
                            });
                            cx.notify();
                        }),
                    ),
                ),
        )
        .child(
            div()
                .id("audit-filter-input")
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
                .text_color(ThemeTokens::color(if settings.audit_filter.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .when(audit_focused && settings.audit_filter.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .child(if settings.audit_filter.is_empty() {
                    "Filter audit log by tool, backend, or rule…".to_string()
                } else {
                    sanitize_single_line(&settings.audit_filter)
                })
                .when(audit_focused && !settings.audit_filter.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 13.0, tokens))
                })
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.state.settings.focus = SettingsFocus::AuditFilter;
                    cx.notify();
                })),
        );

    let filtered_audit: Vec<_> = settings
        .audit_log
        .iter()
        .filter(|entry| {
            if filter_lower.is_empty() {
                return true;
            }
            entry.tool_name.to_lowercase().contains(&filter_lower)
                || entry.backend.to_lowercase().contains(&filter_lower)
                || entry.rule_matched.to_lowercase().contains(&filter_lower)
        })
        .take(50)
        .collect();

    if filtered_audit.is_empty() {
        audit_card = audit_card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("No matching audit entries."),
        );
    } else {
        for entry in filtered_audit {
            let (dec_label, dec_color) = match entry.decision {
                PermissionDecision::AllowOnce => ("Allow Once", tokens.success),
                PermissionDecision::AllowSession => ("Allow Session", tokens.success),
                PermissionDecision::Deny => ("Deny", tokens.danger),
            };
            audit_card =
                audit_card.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(format!(
                                            "{} · {}",
                                            sanitize_single_line(&entry.backend),
                                            sanitize_single_line(&entry.tool_name)
                                        )),
                                )
                                .child(div().text_color(ThemeTokens::color(dec_color)).child(
                                    format!(
                                        "{dec_label} ({})",
                                        sanitize_single_line(&entry.decided_by)
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .truncate()
                                .child(format!(
                                    "rule: {} · args: {}",
                                    sanitize_single_line(&entry.rule_matched),
                                    sanitize_single_line(&entry.args_json)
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
            "Permissions, Safety & Sandbox",
            "Authoritative permission policy, OS sandbox settings, and redacted audit log.",
            tokens,
        ))
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Default Autonomy Mode"),
                        )
                        .child(mode_row),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("OS Sandbox Mode"),
                        )
                        .child(sandbox_row),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Sandbox Network Access"),
                        )
                        .child(
                            option_pill(
                                ("sb-net", 0),
                                if allow_net { "Allowed" } else { "Blocked" },
                                allow_net,
                                tokens,
                            )
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                let next = if allow_net { "false" } else { "true" };
                                app.set_config_value("sandbox", "allow_network", next, cx);
                            })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child(format!(
                            "Allowlist: {} rule(s) · Denylist: {} rule(s) · Protected globs: {} (edit lists in Raw config.toml)",
                            cfg.permissions.shell_allowlist.len(),
                            cfg.permissions.shell_denylist.len(),
                            cfg.permissions.extra_protected_globs.len()
                        )),
                ),
        )
        .child(audit_card)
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
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Workspace Trust Gate"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(trust_desc),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_muted))
                        .child("Supported stages: pre_tool, post_edit, pre_merge, on_stop. Edit hooks.toml directly to configure hook commands; project hooks stay inert until hash-pinned workspace trust is granted."),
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
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Persistent Memory Browser"),
                )
                .child(
                    option_pill(("mem-refresh", 0), "Search / Refresh", false, tokens).on_click(
                        cx.listener(|app, _ev, _w, cx| {
                            if let Some(sid) = app.state.active_session_id.clone() {
                                let cmd = app.state.settings.build_list_memories_command(&sid);
                                app.send(cmd);
                                cx.notify();
                            }
                        }),
                    ),
                ),
        )
        .child(
            div()
                .id("memory-filter-input")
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
                .text_color(ThemeTokens::color(if settings.memory_filter.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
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
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Auto-Compaction"),
                        )
                        .child(
                            option_pill(
                                ("ctx-compact", 0),
                                if auto_compact { "Enabled" } else { "Disabled" },
                                auto_compact,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let next = if auto_compact { "false" } else { "true" };
                                    app.set_config_value("context", "auto_compact", next, cx);
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(format!("Compact At Context Threshold: {compact_pct}%")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(option_pill(("ctx-pct", 0), "−5%", false, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(compact_pct, -5, 20..=u64::MAX)
                                        else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "context",
                                            "compact_at_percent",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(option_pill(("ctx-pct", 1), "+5%", false, tokens).on_click(
                                    cx.listener(move |app, _ev, _w, cx| {
                                        let Some(next) = step_value(compact_pct, 5, 0..=90) else {
                                            return;
                                        };
                                        app.set_config_value(
                                            "context",
                                            "compact_at_percent",
                                            &next.to_string(),
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Persistent Memory"),
                        )
                        .child(
                            option_pill(
                                ("mem-enabled", 0),
                                if mem_enabled { "Enabled" } else { "Disabled" },
                                mem_enabled,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let next = if mem_enabled { "false" } else { "true" };
                                    app.set_config_value("memory", "enabled", next, cx);
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Tree-sitter Repo Map"),
                        )
                        .child(
                            option_pill(
                                ("repo-map", 0),
                                if repo_map { "Enabled" } else { "Disabled" },
                                repo_map,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let next = if repo_map { "false" } else { "true" };
                                    app.set_config_value("repo_map", "enabled", next, cx);
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("LSP Diagnostics"),
                        )
                        .child(
                            option_pill(
                                ("lsp-en", 0),
                                if lsp_enabled { "Enabled" } else { "Disabled" },
                                lsp_enabled,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    let next = if lsp_enabled { "false" } else { "true" };
                                    app.set_config_value("lsp", "enabled", next, cx);
                                },
                            )),
                        ),
                ),
        )
        .child(mem_card)
}

fn render_browser_placeholder(tokens: &ThemeTokens) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Browser & Preview",
            "Integrated CDP automation and live preview.",
            tokens,
        ))
        .child(
            setting_card(tokens)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(ThemeTokens::color(tokens.accent_soft))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.accent))
                                .child("Coming in Phase 5"),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Built-in Chromium CDP automation and live screencast preview are planned for Phase 5. In the meantime, you can attach an external browser MCP server under MCP Servers."),
                ),
        )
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

    let mut table = setting_card(tokens).child(
        div()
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
        table = table.child(
            div()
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
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                    .text_xs()
                    .child(
                        div()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .truncate()
                            .child(format!("{} · {model}", row.backend.as_str())),
                    )
                    .child(
                        div()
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
        .child(table)
}

fn render_keybindings_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    _cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let shortcuts = &app.state.shortcuts;
    let rows = ShortcutAction::ALL
        .map(|action| (action.label(), action.name(), shortcuts.label(action)))
        .into_iter()
        .chain([("Leave the terminal", "fixed", "F6".to_string())]);

    let mut table = setting_card(tokens).child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ThemeTokens::color(tokens.text_primary))
            .child("Shortcuts"),
    );
    for (label, name, keys) in rows {
        table = table.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .py_1()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(label)
                        .child(
                            div()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child(name),
                        ),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.bg_canvas))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(keys),
                ),
        );
    }
    for problem in shortcuts.problems() {
        table = table.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.warning))
                .child(format!("Not used: {}", sanitize_single_line(problem))),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "Keybindings",
            "To change a shortcut, add its name under [keybindings.bindings] in Raw config.toml, such as palette = \"ctrl+shift+p\". On macOS, Cmd works like Ctrl.",
            tokens,
        ))
        .child(table)
}

fn render_data_storage_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let ws = app.state.workspace_root.clone();

    let usage_card = setting_card(tokens)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Local Storage Footprint"),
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
        .child(match &settings.disk_usage {
            Some(report) => div()
                .flex()
                .flex_col()
                .gap_1()
                .text_xs()
                .child(
                    div()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format!(
                            "SQLite Database: {}",
                            format_bytes(report.db_bytes)
                        )),
                )
                .child(
                    div()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format!(
                            "Shadow Git Checkpoints: {}",
                            format_bytes(report.shadow_bytes)
                        )),
                )
                .child(
                    div()
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format!("Managed Worktrees: {}", report.worktree_count)),
                )
                .into_any_element(),
            None => div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Loading storage usage…")
                .into_any_element(),
        });

    let ws_for_cleanup = ws.clone();
    let cleanup_card = setting_card(tokens)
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
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Orphan Worktree Cleanup"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Removes clean, unused Zeal worktrees; dirty or active worktrees are preserved."),
                        ),
                )
                .child(
                    div()
                        .id("cleanup-worktrees-btn")
                        .cursor_pointer()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(ThemeTokens::color(tokens.danger))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.bg_canvas))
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
                ),
        )
        .when_some(settings.last_cleanup.as_ref(), |card, (removed, kept)| {
            let mut result = div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_3()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(format!(
                            "Last cleanup: {removed} removed, {} kept",
                            kept.len()
                        )),
                );
            for wt in kept {
                result = result.child(
                    div()
                        .p_1p5()
                        .rounded_sm()
                        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(format!(
                            "{}: {}",
                            sanitize_single_line(&wt.worktree_id),
                            sanitize_single_line(&wt.reason)
                        )),
                );
            }
            card.child(result)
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
        .child(usage_card)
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
