use super::{
    disclosure_row, empty_card_row, grouped_card, inline_search_bar, option_pill,
    render_editor_lines, row_divider, section_heading, status_badge, toggle_switch,
};
use crate::actions::{sanitize_single_line, sanitize_untrusted_text};
use crate::icons::{Icon, lucide_icon};
use crate::settings_model::{
    SettingsFocus, can_edit_skill, format_compact_number, validate_skill_markdown,
};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar};
use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_protocol::{ExtensionScope, SkillState};

pub(super) fn render_skills_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let mono_px = app.state.appearance.mono_px();
    let query = settings.skills_search.trim().to_lowercase();

    let header = div()
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_3()
        .child(div().flex_1().min_w(px(200.0)).child(section_heading(
            "Skills Hub",
            "Enable or disable discovered skills, inspect SKILL.md, and create or edit global skills.",
            tokens,
        )))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .pt_1()
                .child(
                    option_pill(
                        ("new-skill-toggle", 0),
                        if settings.new_skill_open {
                            "Cancel"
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

    let search_bar = div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .child(inline_search_bar(
            app,
            "skills-search-input",
            &settings.skills_search,
            "Filter skills by name, description, or scope…",
            SettingsFocus::SkillsSearch,
            tokens,
            cx,
        ));

    let new_skill_panel = settings.new_skill_open.then(|| {
        let form = &settings.new_skill_form;
        let check = form.validate();
        let preview = form.render_markdown();
        grouped_card(tokens)
            .child(
                div()
                    .px(px(14.0))
                    .py(px(11.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(lucide_icon(Icon::Plus, 14.0, tokens.accent_text))
                            .child(
                                div()
                                    .text_size(px(font_size::BASE))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child("Create Global Skill"),
                            ),
                    )
                    .child(if check.valid {
                        status_badge("Valid", tokens.status_ready_text, tokens.status_ready_bg)
                    } else {
                        status_badge("Needs fixes", tokens.danger, tokens.status_danger_bg)
                    }),
            )
            .child(row_divider(tokens))
            .child(
                div()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Skill name"),
                            )
                            .child(
                                div()
                                    .id("new-skill-name")
                                    .cursor_text()
                                    .h(px(32.0))
                                    .px_3()
                                    .rounded(px(radius::CONTROL))
                                    .border_1()
                                    .border_color(ThemeTokens::color(
                                        if settings.focus == SettingsFocus::NewSkillName {
                                            tokens.border_focus
                                        } else {
                                            tokens.border_hairline
                                        },
                                    ))
                                    .bg(ThemeTokens::color(tokens.surface_input_subtle))
                                    .flex()
                                    .items_center()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(if form.name.is_empty() {
                                        tokens.text_muted
                                    } else {
                                        tokens.text_primary
                                    }))
                                    .when(
                                        settings.focus == SettingsFocus::NewSkillName
                                            && form.name.is_empty(),
                                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                                    )
                                    .child(if form.name.is_empty() {
                                        "a-z, 0-9, '-', '_'…".to_string()
                                    } else {
                                        sanitize_single_line(&form.name)
                                    })
                                    .when(
                                        settings.focus == SettingsFocus::NewSkillName
                                            && !form.name.is_empty(),
                                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                                    )
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.focus = SettingsFocus::NewSkillName;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Trigger description"),
                            )
                            .child(
                                div()
                                    .id("new-skill-desc")
                                    .cursor_text()
                                    .h(px(32.0))
                                    .px_3()
                                    .rounded(px(radius::CONTROL))
                                    .border_1()
                                    .border_color(ThemeTokens::color(
                                        if settings.focus == SettingsFocus::NewSkillDescription {
                                            tokens.border_focus
                                        } else {
                                            tokens.border_hairline
                                        },
                                    ))
                                    .bg(ThemeTokens::color(tokens.surface_input_subtle))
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
                                        "Single-line summary explaining when agents should use this skill…".to_string()
                                    } else {
                                        sanitize_single_line(&form.description)
                                    })
                                    .when(
                                        settings.focus == SettingsFocus::NewSkillDescription
                                            && !form.description.is_empty(),
                                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                                    )
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.focus =
                                            SettingsFocus::NewSkillDescription;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Instructions (Markdown)"),
                            )
                            .child(
                                div()
                                    .id("new-skill-body")
                                    .cursor_text()
                                    .min_h(px(84.0))
                                    .p_2p5()
                                    .rounded(px(radius::CONTROL))
                                    .border_1()
                                    .border_color(ThemeTokens::color(
                                        if settings.focus == SettingsFocus::NewSkillBody {
                                            tokens.border_focus
                                        } else {
                                            tokens.border_hairline
                                        },
                                    ))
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
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(if check.valid {
                                tokens.status_ready_text
                            } else {
                                tokens.danger
                            }))
                            .child(if check.valid {
                                "Frontmatter valid — ready to save.".to_string()
                            } else {
                                check.errors.join(" ")
                            }),
                    )
                    .child(
                        div()
                            .p_2p5()
                            .rounded(px(radius::CONTROL))
                            .border_1()
                            .border_color(ThemeTokens::color(tokens.border_hairline))
                            .bg(ThemeTokens::color(tokens.bg_code))
                            .font_family(MONO_FONT)
                            .text_size(px((mono_px - 1.0).max(9.0)))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(sanitize_untrusted_text(&preview)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                option_pill(("new-skill-cancel", 0), "Cancel", false, tokens)
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.new_skill_open = false;
                                        app.state.settings.focus = SettingsFocus::None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                option_pill(
                                    ("create-skill-btn", 0),
                                    "Create Global Skill",
                                    check.valid,
                                    tokens,
                                )
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    if let Some(cmd) =
                                        app.state.settings.build_save_new_skill_command()
                                    {
                                        app.send(cmd);
                                    }
                                    cx.notify();
                                })),
                            ),
                    ),
            )
    });

    let mut list_card = grouped_card(tokens);
    if app.state.active_session_id.is_none() {
        list_card = list_card.child(empty_card_row(
            Icon::Sparkles,
            "No active session",
            Some("Open or create a session to discover workspace and global skills."),
            tokens,
        ));
    } else if settings.skills.is_empty() {
        list_card = list_card.child(empty_card_row(
            Icon::Sparkles,
            "No skills discovered yet",
            Some("Create a global skill or refresh after adding SKILL.md files to your workspace."),
            tokens,
        ));
    } else {
        let filtered: Vec<_> = settings
            .skills
            .iter()
            .enumerate()
            .filter(|(_, skill)| {
                if query.is_empty() {
                    return true;
                }
                let scope_label = match skill.scope {
                    ExtensionScope::Global => "global",
                    ExtensionScope::Plugin => "plugin",
                    ExtensionScope::Project => "project",
                };
                let desc = skill.detail.as_deref().unwrap_or(&skill.description);
                skill.name.to_lowercase().contains(&query)
                    || desc.to_lowercase().contains(&query)
                    || skill.description.to_lowercase().contains(&query)
                    || scope_label.contains(&query)
            })
            .collect();

        if filtered.is_empty() {
            list_card = list_card.child(empty_card_row(
                Icon::Search,
                "No matching skills",
                Some("Try filtering by a different name, description, or scope."),
                tokens,
            ));
        } else {
            for (pos, (idx, skill)) in filtered.into_iter().enumerate() {
                if pos > 0 {
                    list_card = list_card.child(row_divider(tokens));
                }
                let scope_label = match skill.scope {
                    ExtensionScope::Global => "Global",
                    ExtensionScope::Plugin => "Plugin",
                    ExtensionScope::Project => "Project",
                };
                let (state_label, state_fg, state_bg, icon_color) = match skill.state {
                    SkillState::Active => (
                        "Enabled",
                        tokens.status_ready_text,
                        tokens.status_ready_bg,
                        tokens.accent_text,
                    ),
                    SkillState::Disabled => (
                        "Disabled",
                        tokens.text_secondary,
                        tokens.surface_subtle,
                        tokens.text_muted,
                    ),
                    SkillState::Shadowed => (
                        "Shadowed",
                        tokens.text_secondary,
                        tokens.surface_subtle,
                        tokens.text_muted,
                    ),
                    SkillState::Untrusted => (
                        "Untrusted",
                        tokens.warning,
                        tokens.status_warning_bg,
                        tokens.warning,
                    ),
                    SkillState::Invalid => (
                        "Invalid",
                        tokens.danger,
                        tokens.status_danger_bg,
                        tokens.danger,
                    ),
                };
                let can_toggle = matches!(skill.state, SkillState::Active | SkillState::Disabled);
                let editable = can_edit_skill(skill.scope);
                let is_selected =
                    settings.selected_skill_name.as_deref() == Some(skill.name.as_str());
                let detail_key = format!("skill:{idx}:{}", skill.name);
                let is_expanded = settings.is_detail_expanded(&detail_key);
                let detail_key_click = detail_key.clone();
                let skill_clone = skill.clone();
                let skill_name_open = skill.name.clone();
                let skill_name_inspect = skill.name.clone();
                let approx_tokens = format_compact_number(skill.bytes.div_ceil(4));
                let summary_text = app.state.shown(&sanitize_single_line(
                    skill.detail.as_deref().unwrap_or(&skill.description),
                ));
                let path_text = app.state.shown_name(&sanitize_single_line(&skill.path));
                let scope_note = match skill.state {
                    SkillState::Untrusted => {
                        "Project skill stays inert until hash-pinned workspace trust is granted."
                    }
                    SkillState::Invalid => {
                        "Fix YAML frontmatter or content errors before enabling this skill."
                    }
                    SkillState::Shadowed => {
                        "Another skill with the same name takes precedence over this entry."
                    }
                    _ if editable => "Global skill — editable directly in Zeal.",
                    _ => "Read-only in Skills Hub (only global skills can be edited).",
                };

                list_card = list_card.child(
                    div()
                        .flex()
                        .flex_col()
                        .rounded(px(radius::ROW))
                        .when(is_selected, |el| {
                            el.bg(ThemeTokens::color(tokens.accent_soft))
                        })
                        .child(
                            div()
                                .id(("skill-row", idx))
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(radius::ROW))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    let ws = (!app.state.workspace_root.is_empty())
                                        .then(|| app.state.workspace_root.clone());
                                    if let Some(cmd) =
                                        app.state.settings.build_get_skill_content_command(
                                            skill_name_open.clone(),
                                            ws,
                                        )
                                    {
                                        app.send(cmd);
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(200.0))
                                        .flex()
                                        .items_start()
                                        .gap_2p5()
                                        .child(
                                            div().pt(px(2.0)).flex_shrink_0().child(lucide_icon(
                                                Icon::Sparkles,
                                                14.0,
                                                icon_color,
                                            )),
                                        )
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
                                                        .flex_wrap()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(font_size::BASE))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(ThemeTokens::color(
                                                                    tokens.text_primary,
                                                                ))
                                                                .child(sanitize_single_line(
                                                                    &skill.name,
                                                                )),
                                                        )
                                                        .child(status_badge(
                                                            state_label,
                                                            state_fg,
                                                            state_bg,
                                                        )),
                                                )
                                                .when(!summary_text.is_empty(), |col| {
                                                    col.child(
                                                        div()
                                                            .text_size(px(font_size::TRIGGER))
                                                            .text_color(ThemeTokens::color(
                                                                if skill.state
                                                                    == SkillState::Invalid
                                                                {
                                                                    tokens.danger
                                                                } else {
                                                                    tokens.text_secondary
                                                                },
                                                            ))
                                                            .truncate()
                                                            .child(summary_text),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(ThemeTokens::color(
                                                            tokens.text_secondary,
                                                        ))
                                                        .child(format!(
                                                            "{scope_label} · ~{approx_tokens} tok"
                                                        )),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            option_pill(
                                                ("skill-inspect", idx),
                                                if editable { "Edit" } else { "Inspect" },
                                                is_selected,
                                                tokens,
                                            )
                                            .on_click(
                                                cx.listener(move |app, _ev, _w, cx| {
                                                    cx.stop_propagation();
                                                    let ws = (!app.state.workspace_root.is_empty())
                                                        .then(|| app.state.workspace_root.clone());
                                                    if let Some(cmd) = app
                                                        .state
                                                        .settings
                                                        .build_get_skill_content_command(
                                                            skill_name_inspect.clone(),
                                                            ws,
                                                        )
                                                    {
                                                        app.send(cmd);
                                                    }
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                        .when(can_toggle, |row| {
                                            let is_on = skill.state == SkillState::Active;
                                            row.child(
                                                toggle_switch(("skill-toggle", idx), is_on, tokens)
                                                    .on_click(cx.listener(
                                                        move |app, _ev, _w, cx| {
                                                            cx.stop_propagation();
                                                            let sid =
                                                                app.state.active_session_id.clone();
                                                            let ws = (!app
                                                                .state
                                                                .workspace_root
                                                                .is_empty())
                                                            .then(|| {
                                                                app.state.workspace_root.clone()
                                                            });
                                                            let cmds = app
                                                                .state
                                                                .settings
                                                                .build_toggle_skill_commands(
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
                                ),
                        )
                        .child(
                            disclosure_row(
                                ("skill-detail-toggle", idx),
                                "Details",
                                None,
                                is_expanded,
                                tokens,
                            )
                            .on_click(cx.listener(
                                move |app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    app.state.settings.toggle_detail(&detail_key_click);
                                    cx.notify();
                                },
                            )),
                        )
                        .when(is_expanded, |el| {
                            el.child(
                                div()
                                    .mx_3()
                                    .mb_2p5()
                                    .p_2p5()
                                    .rounded(px(radius::CONTROL))
                                    .bg(ThemeTokens::color(tokens.surface_subtle))
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(scope_note),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(MONO_FONT)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(format!("{path_text} ({} bytes)", skill.bytes)),
                                    ),
                            )
                        }),
                );
            }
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
            .map(|path| app.state.shown_name(&sanitize_single_line(path)))
            .unwrap_or_default();

        grouped_card(tokens)
            .child(
                div()
                    .px(px(14.0))
                    .py(px(12.0))
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(px(font_size::BASE))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(format!(
                                                "SKILL.md — {}",
                                                sanitize_single_line(name)
                                            )),
                                    )
                                    .child(if editable {
                                        status_badge(
                                            "Editable",
                                            tokens.accent_text,
                                            tokens.accent_soft,
                                        )
                                    } else {
                                        status_badge(
                                            "Read-only",
                                            tokens.text_secondary,
                                            tokens.surface_subtle,
                                        )
                                    })
                                    .child(if check.valid {
                                        status_badge(
                                            "Valid YAML",
                                            tokens.status_ready_text,
                                            tokens.status_ready_bg,
                                        )
                                    } else {
                                        status_badge(
                                            "Invalid",
                                            tokens.danger,
                                            tokens.status_danger_bg,
                                        )
                                    }),
                            )
                            .when(!path_display.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .truncate()
                                        .child(path_display),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(editable, |row| {
                                row.child(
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
                                )
                            })
                            .child(
                                option_pill(("skill-close", 0), "Close", false, tokens).on_click(
                                    cx.listener(|app, _ev, _w, cx| {
                                        app.state.settings.selected_skill_name = None;
                                        if app.state.settings.focus == SettingsFocus::SkillEditor {
                                            app.state.settings.focus = SettingsFocus::None;
                                        }
                                        cx.notify();
                                    }),
                                ),
                            ),
                    ),
            )
            .when(!check.valid, |card| {
                card.child(
                    div()
                        .px(px(14.0))
                        .pb_2()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.danger))
                        .child(check.errors.join(" ")),
                )
            })
            .child(row_divider(tokens))
            .child(
                div().p(px(12.0)).child(
                    div()
                        .id("skill-md-editor")
                        .when(editable, |el| el.cursor_text())
                        .min_h(px(140.0))
                        .max_h(px(280.0))
                        .overflow_y_scroll()
                        .p_2p5()
                        .rounded(px(radius::CONTROL))
                        .border_1()
                        .border_color(ThemeTokens::color(
                            if editable && settings.focus == SettingsFocus::SkillEditor {
                                tokens.border_focus
                            } else {
                                tokens.border_hairline
                            },
                        ))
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
                ),
            )
    });

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(header)
        .child(search_bar)
        .when_some(new_skill_panel, |el, panel| el.child(panel))
        .child(list_card)
        .when_some(editor_panel, |el, panel| el.child(panel))
}
