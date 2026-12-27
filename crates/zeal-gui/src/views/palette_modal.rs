//! Command Palette (`Ctrl/Cmd+K`) modal overlay (virtualized for 20,000+ items)
//! and in-window confirmation dialog for destructive/mutating actions.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::palette::{PaletteAction, PaletteDisplayRow, build_palette_display_rows};
use crate::state::{NewProjectField, NewProjectMode};
use crate::theme::{ThemeTokens, radius};
use crate::views::{ZealGuiApp, caret_bar};
use gpui::{
    Animation, AnimationExt, Context, FontWeight, IntoElement, ParentElement, Styled, div,
    prelude::*, px, uniform_list,
};

fn icon_for_palette_action(action: &PaletteAction) -> Icon {
    match action {
        PaletteAction::NewSession => Icon::Plus,
        PaletteAction::SwitchSession(_) => Icon::MessageSquarePlus,
        PaletteAction::OpenSideChat => Icon::MessageSquarePlus,
        PaletteAction::OpenDiffs => Icon::FileDiff,
        PaletteAction::OpenFiles | PaletteAction::OpenFile(_) => Icon::File,
        PaletteAction::OpenCheckpoints => Icon::Clock,
        PaletteAction::OpenTerminal => Icon::SquareTerminal,
        PaletteAction::ToggleLeftPane => Icon::PanelLeft,
        PaletteAction::ToggleRightPane => Icon::PanelRight,
        PaletteAction::ToggleFocusMode => Icon::Square,
        PaletteAction::SwitchBackendHandoff => Icon::ArrowRight,
        PaletteAction::SetAutonomyMode(_) => Icon::Shield,
        PaletteAction::CompactSession => Icon::Archive,
        PaletteAction::OpenSettings
        | PaletteAction::OpenSettingsSection(_)
        | PaletteAction::OpenRawConfig
        | PaletteAction::OpenProfile
        | PaletteAction::OpenSkillsHub => Icon::Settings,
    }
}

pub(crate) fn render_palette_modal(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let palette = &app.state.palette;
    let query = palette.query();
    let query_display = if query.is_empty() {
        "Search chats, settings, commands, or files…".to_string()
    } else {
        query.to_string()
    };

    let filtered_refs = palette.filtered_items();
    let display_rows = build_palette_display_rows(&filtered_refs);
    let filtered: Vec<(Icon, String, Option<String>)> = filtered_refs
        .into_iter()
        .map(|item| {
            (
                icon_for_palette_action(&item.action),
                sanitize_single_line(&item.label),
                item.shortcut.as_deref().map(sanitize_single_line),
            )
        })
        .collect();
    let selected = palette.selected_index();
    let row_count = display_rows.len();
    let tokens_copy = *tokens;

    let list_el = if filtered.is_empty() {
        div()
            .px_3()
            .py_6()
            .flex()
            .justify_center()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child("No matching chats, settings, commands, or files.")
            .into_any_element()
    } else {
        uniform_list(
            "palette-items-list",
            row_count,
            cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|row_idx| match &display_rows[row_idx] {
                        PaletteDisplayRow::Header { title, has_divider } => div()
                            .id(("palette-hdr", row_idx))
                            .w_full()
                            .h(px(36.0))
                            .px_3()
                            .flex()
                            .flex_col()
                            .justify_end()
                            .pb_1()
                            .when(*has_divider, |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .h(px(1.0))
                                        .mb_1p5()
                                        .bg(ThemeTokens::color(tokens_copy.border_hairline)),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ThemeTokens::color(tokens_copy.text_muted))
                                    .child(title.clone()),
                            )
                            .into_any_element(),
                        PaletteDisplayRow::Item { filtered_index } => {
                            let idx = *filtered_index;
                            let (icon, label, shortcut) = &filtered[idx];
                            let is_sel = idx == selected;
                            let icon_color = if is_sel {
                                tokens_copy.text_primary
                            } else {
                                tokens_copy.text_muted
                            };
                            div()
                                .id(("palette-row", idx))
                                .cursor_pointer()
                                .w_full()
                                .h(px(36.0))
                                .px_3()
                                .rounded(px(radius::ROW))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .when(is_sel, |row| {
                                    row.bg(ThemeTokens::color(tokens_copy.surface_active_item))
                                })
                                .when(!is_sel, |row| {
                                    row.hover(|s| {
                                        s.bg(ThemeTokens::color(tokens_copy.surface_subtle))
                                    })
                                })
                                .on_click(cx.listener(move |app, _ev, _w, cx| {
                                    app.confirm_palette_index(idx, cx);
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_2p5()
                                        .child(lucide_icon(*icon, 15.0, icon_color))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_sm()
                                                .text_color(ThemeTokens::color(
                                                    tokens_copy.text_primary,
                                                ))
                                                .truncate()
                                                .child(label.clone()),
                                        ),
                                )
                                .when_some(shortcut.clone(), |row, sc| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_md()
                                            .bg(ThemeTokens::color(tokens_copy.bg_pill))
                                            .text_xs()
                                            .text_color(ThemeTokens::color(
                                                tokens_copy.text_secondary,
                                            ))
                                            .child(sc),
                                    )
                                })
                                .into_any_element()
                        }
                    })
                    .collect()
            }),
        )
        .h(px(360.0))
        .w_full()
        .into_any_element()
    };

    let dur = popup_duration(app.state.appearance.reduced_motion);

    div()
        .id("palette-backdrop")
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(ThemeTokens::color(0x00000066))
        .flex()
        .items_start()
        .justify_center()
        .pt(px(72.0))
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.close_palette(cx);
        }))
        .child(
            div()
                .id("palette-dialog")
                .w(px(560.0))
                .max_w(px(560.0))
                .p_2()
                .rounded(px(radius::MODAL))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.popover_bg()))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_1()
                .on_click(cx.listener(|_app, _ev, _w, cx| {
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .px_3()
                        .py_2p5()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .text_sm()
                        .text_color(ThemeTokens::color(if query.is_empty() {
                            tokens.text_muted
                        } else {
                            tokens.text_primary
                        }))
                        .child(lucide_icon(Icon::Search, 16.0, tokens.text_muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .when(query.is_empty(), |row| {
                                    row.child(caret_bar(app.caret_visible, 16.0, tokens))
                                        .child(query_display.clone())
                                })
                                .when(!query.is_empty(), |row| {
                                    row.child(query_display).child(caret_bar(
                                        app.caret_visible,
                                        16.0,
                                        tokens,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_muted))
                                .child("Esc"),
                        ),
                )
                .child(list_el)
                .with_animation(
                    "palette-dialog-enter",
                    Animation::new(dur).with_easing(ease_out_cubic),
                    |el, delta| el.opacity(delta).mt(px((1.0 - delta) * -10.0)),
                ),
        )
        .with_animation(
            "palette-backdrop-enter",
            Animation::new(dur).with_easing(ease_out_cubic),
            |el, delta| el.opacity(delta),
        )
}

pub(crate) fn render_confirmation_modal(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    let pending = app.state.pending_confirmation.as_ref()?;
    let title = pending.title();
    let description = pending.description();
    let confirm_label = pending.confirm_label();
    let is_auto_warning = matches!(
        pending,
        crate::actions::PendingConfirmation::EnableAutoMode { .. }
    );

    let dur = popup_duration(app.state.appearance.reduced_motion);

    Some(
        div()
            .id("confirm-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(ThemeTokens::color(0x00000077))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.cancel_confirmation();
                cx.notify();
            }))
            .child(
                div()
                    .id("confirm-dialog")
                    .w(px(440.0))
                    .p_4()
                    .rounded_2xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.popover_bg()))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .on_click(cx.listener(|_app, _ev, _w, cx| {
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(lucide_icon(
                                Icon::TriangleExclamationPoint,
                                16.0,
                                if is_auto_warning {
                                    tokens.warning
                                } else {
                                    tokens.danger
                                },
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(description),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .pt_1()
                            .child(
                                div()
                                    .id("confirm-cancel-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(ThemeTokens::color(tokens.bg_pill))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Cancel")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.cancel_confirmation();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("confirm-ok-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(ThemeTokens::color(if is_auto_warning {
                                        tokens.warning
                                    } else {
                                        tokens.danger
                                    }))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.bg_canvas))
                                    .child(confirm_label)
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.confirm_pending_action(cx);
                                    })),
                            ),
                    )
                    .with_animation(
                        "confirm-dialog-enter",
                        Animation::new(dur).with_easing(ease_out_cubic),
                        |el, delta| el.opacity(delta).mt(px((1.0 - delta) * 10.0)),
                    ),
            )
            .with_animation(
                "confirm-backdrop-enter",
                Animation::new(dur).with_easing(ease_out_cubic),
                |el, delta| el.opacity(delta),
            ),
    )
}

pub(crate) fn render_new_project_modal(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    let modal = &app.state.new_project_modal;
    if !modal.open {
        return None;
    }
    let mode = modal.mode;
    let focus = modal.focus;
    let name_display = if modal.name.is_empty() {
        if mode == NewProjectMode::CreateNew {
            "my-project".to_string()
        } else {
            "Optional project label…".to_string()
        }
    } else {
        sanitize_single_line(&modal.name)
    };
    let folder_display = if modal.folder.is_empty() {
        if mode == NewProjectMode::CreateNew {
            "Parent directory…".to_string()
        } else {
            "Select or enter folder path…".to_string()
        }
    } else {
        sanitize_single_line(&modal.folder)
    };
    let preview_path = if mode == NewProjectMode::CreateNew {
        modal
            .target_path()
            .map(|p| sanitize_single_line(&p.to_string_lossy()))
    } else {
        None
    };
    let init_git = modal.init_git;
    let error_msg = modal.error.clone();
    let dur = popup_duration(app.state.appearance.reduced_motion);

    Some(
        div()
            .id("new-project-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(ThemeTokens::color(0x00000077))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.new_project_modal.close();
                cx.notify();
            }))
            .child(
                div()
                    .id("new-project-dialog")
                    .w(px(460.0))
                    .p_5()
                    .rounded_2xl()
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .bg(ThemeTokens::color(tokens.popover_bg()))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .on_click(cx.listener(|_app, _ev, _w, cx| {
                        cx.stop_propagation();
                    }))
                    // Header
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(lucide_icon(Icon::FolderPlus, 16.0, tokens.accent))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child("Add Project"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("new-project-close-btn")
                                    .cursor_pointer()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded_full()
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(lucide_icon(Icon::X, 14.0, tokens.text_muted))
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.new_project_modal.close();
                                        cx.notify();
                                    })),
                            ),
                    )
                    // Mode switcher: Open Folder vs Create New
                    .child(
                        div()
                            .w_full()
                            .p_0p5()
                            .rounded_xl()
                            .bg(ThemeTokens::color(tokens.bg_canvas))
                            .flex()
                            .items_center()
                            .gap_0p5()
                            .child(
                                div()
                                    .id("new-project-mode-open")
                                    .cursor_pointer()
                                    .flex_1()
                                    .py_1p5()
                                    .rounded_lg()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .when(mode == NewProjectMode::OpenExisting, |el| {
                                        el.bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                    })
                                    .text_color(ThemeTokens::color(
                                        if mode == NewProjectMode::OpenExisting {
                                            tokens.text_primary
                                        } else {
                                            tokens.text_muted
                                        },
                                    ))
                                    .child("Open Folder")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.new_project_modal.mode =
                                            NewProjectMode::OpenExisting;
                                        app.state.new_project_modal.focus = NewProjectField::Folder;
                                        app.state.new_project_modal.error = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("new-project-mode-create")
                                    .cursor_pointer()
                                    .flex_1()
                                    .py_1p5()
                                    .rounded_lg()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .when(mode == NewProjectMode::CreateNew, |el| {
                                        el.bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                    })
                                    .text_color(ThemeTokens::color(
                                        if mode == NewProjectMode::CreateNew {
                                            tokens.text_primary
                                        } else {
                                            tokens.text_muted
                                        },
                                    ))
                                    .child("Create New")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.new_project_modal.mode =
                                            NewProjectMode::CreateNew;
                                        app.state.new_project_modal.focus = NewProjectField::Name;
                                        app.state.new_project_modal.error = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    // Project Name field
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(if mode == NewProjectMode::CreateNew {
                                        "Project Name"
                                    } else {
                                        "Project Name (optional)"
                                    }),
                            )
                            .child(
                                div()
                                    .id("new-project-name-input")
                                    .cursor_text()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .rounded_xl()
                                    .border_1()
                                    .border_color(ThemeTokens::color(tokens.border_hairline))
                                    .bg(ThemeTokens::color(tokens.bg_canvas))
                                    .flex()
                                    .items_center()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(if modal.name.is_empty() {
                                        tokens.text_muted
                                    } else {
                                        tokens.text_primary
                                    }))
                                    .when(
                                        focus == NewProjectField::Name && modal.name.is_empty(),
                                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                                    )
                                    .child(div().min_w_0().truncate().child(name_display))
                                    .when(
                                        focus == NewProjectField::Name && !modal.name.is_empty(),
                                        |row| row.child(caret_bar(app.caret_visible, 13.0, tokens)),
                                    )
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.new_project_modal.focus = NewProjectField::Name;
                                        cx.notify();
                                    })),
                            ),
                    )
                    // Folder selector row
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(if mode == NewProjectMode::CreateNew {
                                        "Parent Location"
                                    } else {
                                        "Project Folder"
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("new-project-folder-input")
                                            .cursor_text()
                                            .flex_1()
                                            .min_w_0()
                                            .px_3()
                                            .py_2()
                                            .rounded_xl()
                                            .border_1()
                                            .border_color(ThemeTokens::color(
                                                tokens.border_hairline,
                                            ))
                                            .bg(ThemeTokens::color(tokens.bg_canvas))
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(
                                                if modal.folder.is_empty() {
                                                    tokens.text_muted
                                                } else {
                                                    tokens.text_primary
                                                },
                                            ))
                                            .when(
                                                focus == NewProjectField::Folder
                                                    && modal.folder.is_empty(),
                                                |row| {
                                                    row.child(caret_bar(
                                                        app.caret_visible,
                                                        13.0,
                                                        tokens,
                                                    ))
                                                },
                                            )
                                            .child(div().min_w_0().truncate().child(folder_display))
                                            .when(
                                                focus == NewProjectField::Folder
                                                    && !modal.folder.is_empty(),
                                                |row| {
                                                    row.child(caret_bar(
                                                        app.caret_visible,
                                                        13.0,
                                                        tokens,
                                                    ))
                                                },
                                            )
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                app.state.new_project_modal.focus =
                                                    NewProjectField::Folder;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("new-project-browse-btn")
                                            .cursor_pointer()
                                            .flex_shrink_0()
                                            .px_3()
                                            .py_2()
                                            .rounded_xl()
                                            .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                            .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(lucide_icon(
                                                Icon::FolderOpen,
                                                13.0,
                                                tokens.text_secondary,
                                            ))
                                            .child("Browse…")
                                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                                app.browse_new_project_folder(cx);
                                            })),
                                    ),
                            )
                            .when_some(preview_path, |col, path| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_muted))
                                        .truncate()
                                        .child(format!("Creates: {path}")),
                                )
                            }),
                    )
                    // Git init option in Create New mode
                    .when(mode == NewProjectMode::CreateNew, |dlg| {
                        dlg.child(
                            div()
                                .id("new-project-git-toggle")
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_3()
                                .py_2()
                                .rounded_xl()
                                .bg(ThemeTokens::color(tokens.bg_canvas))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.text_secondary))
                                        .child(lucide_icon(
                                            Icon::GitBranch,
                                            13.0,
                                            tokens.text_muted,
                                        ))
                                        .child("Initialize Git repository"),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_md()
                                        .bg(ThemeTokens::color(if init_git {
                                            tokens.accent_soft
                                        } else {
                                            tokens.bg_pill
                                        }))
                                        .text_xs()
                                        .text_color(ThemeTokens::color(if init_git {
                                            tokens.accent_text
                                        } else {
                                            tokens.text_muted
                                        }))
                                        .child(if init_git { "On" } else { "Off" }),
                                )
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state.new_project_modal.init_git =
                                        !app.state.new_project_modal.init_git;
                                    cx.notify();
                                })),
                        )
                    })
                    // Error banner
                    .when_some(error_msg, |dlg, err| {
                        dlg.child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded_xl()
                                .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.danger))
                                .child(sanitize_single_line(&err)),
                        )
                    })
                    // Footer buttons
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .pt_1()
                            .child(
                                div()
                                    .id("new-project-cancel-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_xl()
                                    .bg(ThemeTokens::color(tokens.bg_surface_elevated))
                                    .hover(|s| s.bg(ThemeTokens::color(tokens.bg_pill)))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Cancel")
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.state.new_project_modal.close();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("new-project-submit-btn")
                                    .cursor_pointer()
                                    .px_3p5()
                                    .py_1p5()
                                    .rounded_xl()
                                    .bg(ThemeTokens::color(tokens.accent))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.bg_canvas))
                                    .child(if mode == NewProjectMode::CreateNew {
                                        "Create Project"
                                    } else {
                                        "Open Project"
                                    })
                                    .on_click(cx.listener(|app, _ev, _w, cx| {
                                        app.submit_new_project(cx);
                                    })),
                            ),
                    )
                    .with_animation(
                        "new-project-dialog-enter",
                        Animation::new(dur).with_easing(ease_out_cubic),
                        |el, delta| el.opacity(delta).mt(px((1.0 - delta) * 10.0)),
                    ),
            )
            .with_animation(
                "new-project-backdrop-enter",
                Animation::new(dur).with_easing(ease_out_cubic),
                |el, delta| el.opacity(delta),
            ),
    )
}
