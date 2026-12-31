//! Command Palette (`Ctrl/Cmd+K`) modal overlay (virtualized for 20,000+ items)
//! and in-window confirmation dialog for destructive/mutating actions.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::icons::{Icon, lucide_icon};
use crate::palette::{
    CommandPaletteState, PaletteAction, PaletteDisplayRow, PaletteScrollPlan,
    build_palette_display_rows, plan_palette_scroll,
};
use crate::state::{NewProjectField, NewProjectMode};
use crate::theme::{ThemeTokens, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Animation, AnimationExt, Context, FontWeight, IntoElement, ParentElement, Styled, div,
    prelude::*, px, uniform_list,
};

pub(crate) const PALETTE_ROW_HEIGHT_PX: f32 = 36.0;
pub(crate) const PALETTE_LIST_HEIGHT_PX: f32 = 360.0;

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
        PaletteAction::StopTurn => Icon::Square,
        PaletteAction::ReconnectDaemon => Icon::RotateCcw,
        PaletteAction::OpenSettings
        | PaletteAction::OpenSettingsSection(_)
        | PaletteAction::OpenRawConfig
        | PaletteAction::OpenProfile
        | PaletteAction::OpenSkillsHub => Icon::Settings,
        PaletteAction::OpenConnections => Icon::Puzzle,
    }
}

/// Consumes any pending palette reveal request and applies minimal scroll adjustment
/// to `scroll_handle` so manual wheel scrolling is never overwritten on idle renders.
pub(crate) fn sync_palette_scroll(
    palette: &mut CommandPaletteState,
    scroll_handle: &gpui::UniformListScrollHandle,
) {
    let Some(req) = palette.take_pending_reveal() else {
        return;
    };
    let filtered_refs = palette.filtered_items();
    if filtered_refs.is_empty() {
        let mut st = scroll_handle.0.borrow_mut();
        st.base_handle.set_offset(gpui::point(px(0.0), px(0.0)));
        st.deferred_scroll_to_item = None;
        return;
    }

    let (scroll_top, viewport_h) = {
        let st = scroll_handle.0.borrow();
        let top = (-f32::from(st.base_handle.offset().y)).max(0.0);
        let height = st
            .last_item_size
            .map(|s| f32::from(s.item.height))
            .filter(|&h| h > 0.0)
            .unwrap_or(PALETTE_LIST_HEIGHT_PX);
        (top, height)
    };

    let display_rows = build_palette_display_rows(&filtered_refs);
    let plan = plan_palette_scroll(
        &display_rows,
        palette.selected_filtered_index(),
        req,
        scroll_top,
        viewport_h,
        PALETTE_ROW_HEIGHT_PX,
    );

    match plan {
        PaletteScrollPlan::KeepCurrent => {}
        PaletteScrollPlan::ResetTop => {
            scroll_handle
                .0
                .borrow_mut()
                .base_handle
                .set_offset(gpui::point(px(0.0), px(0.0)));
            scroll_handle.scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        }
        PaletteScrollPlan::ScrollToRow {
            row_index,
            align_top: true,
            leading_context_rows,
        } => {
            scroll_handle.scroll_to_item_with_offset(
                row_index,
                gpui::ScrollStrategy::Top,
                leading_context_rows,
            );
        }
        PaletteScrollPlan::ScrollToRow {
            row_index,
            align_top: false,
            ..
        } => {
            scroll_handle.scroll_to_item(row_index, gpui::ScrollStrategy::Bottom);
        }
    }
}

pub(crate) fn render_palette_modal(
    app: &ZealGuiApp,
    scroll_handle: &gpui::UniformListScrollHandle,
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
    let selected = palette.selected_filtered_index();
    let selected_full_label = selected
        .and_then(|idx| filtered.get(idx))
        .map(|(_, label, _)| app.state.shown(label))
        .filter(|label| label.chars().count() > 60);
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
            cx.processor(move |app, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|row_idx| match &display_rows[row_idx] {
                        PaletteDisplayRow::Header { title, has_divider } => div()
                            .id(("palette-hdr", row_idx))
                            .w_full()
                            .h(px(PALETTE_ROW_HEIGHT_PX))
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
                            let shown_label = app.state.shown(label);
                            let is_sel = selected == Some(idx);
                            let icon_color = if is_sel {
                                tokens_copy.text_primary
                            } else {
                                tokens_copy.text_muted
                            };
                            div()
                                .id(("palette-row", idx))
                                .cursor_pointer()
                                .w_full()
                                .h(px(PALETTE_ROW_HEIGHT_PX))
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
                                .when(!label.is_empty(), |row| {
                                    row.tooltip(text_tooltip(shown_label.clone(), &tokens_copy))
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
                                                .child(shown_label.clone()),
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
        .h(px(PALETTE_LIST_HEIGHT_PX))
        .w_full()
        .track_scroll(scroll_handle.clone())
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
                .when_some(selected_full_label, |dialog, full_label| {
                    dialog.child(
                        div()
                            .id("palette-selected-full-title")
                            .px_3()
                            .py_1p5()
                            .border_t_1()
                            .border_color(ThemeTokens::color(tokens.border_hairline))
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(full_label),
                    )
                })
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
    use crate::actions::PendingConfirmation;
    let mut drawn = pending.clone();
    match &mut drawn {
        PendingConfirmation::DeleteProject { display_name, .. }
        | PendingConfirmation::HideProject { display_name, .. } => {
            *display_name = app.state.shown_name(display_name);
        }
        PendingConfirmation::RelocateProject { from, to, .. } => {
            *from = app.state.shown_name(from);
            *to = app.state.shown_name(to);
        }
        PendingConfirmation::CleanupOrphanWorktrees { workspace_root } => {
            *workspace_root = app.state.shown_name(workspace_root);
        }
        PendingConfirmation::RemoveAccount { name, .. } => {
            *name = app.state.shown_name(name);
        }
        _ => {}
    }
    let description = app.state.shown(&drawn.description());
    let confirm_label = pending.confirm_label();
    let is_auto_warning = matches!(
        pending,
        crate::actions::PendingConfirmation::EnableAutoMode { .. }
    );
    // Nothing is lost by these, so they are not shown as a danger.
    let is_reversible = matches!(
        pending,
        crate::actions::PendingConfirmation::HideProject { .. }
            | crate::actions::PendingConfirmation::RelocateProject { .. }
            | crate::actions::PendingConfirmation::RemoveAccount { .. }
    );
    let offers_continue = matches!(
        pending,
        crate::actions::PendingConfirmation::RetryTurnWithSideEffects { .. }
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
                                } else if is_reversible {
                                    tokens.accent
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
                            .when(offers_continue, |row| {
                                row.child(
                                    div()
                                        .id("confirm-continue-btn")
                                        .cursor_pointer()
                                        .px_3()
                                        .py_1p5()
                                        .rounded_lg()
                                        .bg(ThemeTokens::color(tokens.accent))
                                        .text_xs()
                                        .text_color(ThemeTokens::color(tokens.surface_canvas))
                                        .child("Continue Instead")
                                        .on_click(cx.listener(|app, _ev, _w, cx| {
                                            app.continue_turn(cx);
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .id("confirm-ok-btn")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_lg()
                                    .bg(ThemeTokens::color(if is_auto_warning {
                                        tokens.warning
                                    } else if is_reversible {
                                        tokens.accent
                                    } else {
                                        tokens.danger
                                    }))
                                    .text_xs()
                                    .text_color(ThemeTokens::color(tokens.bg_canvas))
                                    .child(confirm_label)
                                    .on_click(cx.listener(|app, _ev, window, cx| {
                                        app.confirm_pending_action(window, cx);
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

const NEW_PROJECT_FOLDER_VISIBLE_CHARS: usize = 40;
const NEW_PROJECT_NAME_VISIBLE_CHARS: usize = 52;
const NEW_PROJECT_PREVIEW_VISIBLE_CHARS: usize = 54;

/// Splits a path into `(root_with_sep, rest, preferred_sep)`.
///
/// Recognizes Windows UNC shares (`\\server\share\` or `//server/share/`),
/// Windows drive roots (`C:\` or `C:/`), and Unix roots (`/`).
fn split_path_root(path: &str) -> (&str, &str, char) {
    let sep = if path.contains('\\') { '\\' } else { '/' };
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && (path.starts_with(r"\\") || path.starts_with("//")) {
        let unc_sep = if path.starts_with(r"\\") { '\\' } else { '/' };
        let after_prefix = &path[2..];
        if let Some(server_end) = after_prefix.find(['\\', '/'])
            && server_end > 0
        {
            let after_server = &after_prefix[server_end + 1..];
            let share_end = after_server.find(['\\', '/']).unwrap_or(after_server.len());
            if share_end > 0 {
                let root_end = 2 + server_end + 1 + share_end;
                let with_sep = if path
                    .as_bytes()
                    .get(root_end)
                    .is_some_and(|b| *b == b'\\' || *b == b'/')
                {
                    root_end + 1
                } else {
                    root_end
                };
                return (&path[..with_sep], &path[with_sep..], unc_sep);
            }
        }
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return (&path[..3], &path[3..], bytes[2] as char);
    }
    if let Some(rest) = path.strip_prefix('/') {
        return (&path[..1], rest, '/');
    }
    ("", path, sep)
}

/// Elides the middle of a filesystem path to at most `max_chars` characters while
/// preserving its root (drive letter, UNC share, or Unix `/`) and trailing segments.
pub(crate) fn elide_path_middle(path: &str, max_chars: usize) -> String {
    let total_chars = path.chars().count();
    if total_chars <= max_chars {
        return path.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    if max_chars == 1 {
        return "…".to_string();
    }

    let (root, rest, sep) = split_path_root(path);
    let segments: Vec<&str> = rest
        .split(['\\', '/'])
        .filter(|segment| !segment.is_empty())
        .collect();
    let has_trailing_sep = !segments.is_empty() && (rest.ends_with('\\') || rest.ends_with('/'));

    let prefix = format!("{root}…");
    let prefix_chars = prefix.chars().count();

    if segments.is_empty() || prefix_chars >= max_chars {
        let tail: Vec<char> = path.chars().collect();
        let keep = max_chars.saturating_sub(1);
        let tail_str: String = tail[tail.len().saturating_sub(keep)..].iter().collect();
        return format!("…{tail_str}");
    }

    let mut kept_len = 0usize;
    let mut kept_start = segments.len();
    for (idx, segment) in segments.iter().enumerate().rev() {
        let seg_chars = segment.chars().count();
        let added = if kept_start == segments.len() {
            seg_chars + usize::from(has_trailing_sep)
        } else {
            1 + seg_chars
        };
        if prefix_chars + 1 + kept_len + added <= max_chars {
            kept_len += added;
            kept_start = idx;
        } else {
            break;
        }
    }

    if kept_start < segments.len() {
        let mut tail = segments[kept_start..].join(&sep.to_string());
        if has_trailing_sep {
            tail.push(sep);
        }
        return format!("{prefix}{sep}{tail}");
    }

    // Even the final segment alone exceeds the remaining budget: show its tail chars.
    let last = segments[segments.len() - 1];
    let budget = max_chars.saturating_sub(prefix_chars + 1 + usize::from(has_trailing_sep));
    if budget == 0 {
        return prefix;
    }
    let last_chars: Vec<char> = last.chars().collect();
    let tail_str: String = last_chars[last_chars.len().saturating_sub(budget)..]
        .iter()
        .collect();
    let mut out = format!("{prefix}{sep}{tail_str}");
    if has_trailing_sep {
        out.push(sep);
    }
    out
}

/// Horizontal display slice of a single-line editable field centered around the caret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EditableTextWindow {
    pub(crate) before: String,
    pub(crate) after: String,
    pub(crate) clipped_left: bool,
    pub(crate) clipped_right: bool,
}

/// Computes a caret-following horizontal window of `text` without mutating it.
pub(crate) fn editable_text_window(
    text: &str,
    cursor_byte: usize,
    max_chars: usize,
) -> EditableTextWindow {
    let mut clamped = cursor_byte.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let chars: Vec<char> = text.chars().collect();
    let total = chars.len();
    let cursor_char = text[..clamped].chars().count();

    if max_chars == 0 {
        return EditableTextWindow {
            before: String::new(),
            after: String::new(),
            clipped_left: cursor_char > 0,
            clipped_right: cursor_char < total,
        };
    }

    if total <= max_chars {
        return EditableTextWindow {
            before: text[..clamped].to_string(),
            after: text[clamped..].to_string(),
            clipped_left: false,
            clipped_right: false,
        };
    }

    let lookahead = (max_chars / 4).min(8);
    let mut start = cursor_char.saturating_sub(max_chars.saturating_sub(lookahead));
    let mut end = (start + max_chars).min(total);
    if end < cursor_char {
        end = cursor_char;
        start = end.saturating_sub(max_chars);
    }
    if end - start < max_chars {
        start = total.saturating_sub(max_chars);
        end = total;
    }

    let mut clipped_left = start > 0;
    let mut clipped_right = end < total;
    if max_chars >= 3 {
        if clipped_left && start < cursor_char {
            start += 1;
        }
        if clipped_right && end > cursor_char {
            end -= 1;
        }
        clipped_left = start > 0;
        clipped_right = end < total;
    }

    let before_slice: String = chars[start..cursor_char].iter().collect();
    let after_slice: String = chars[cursor_char..end].iter().collect();
    EditableTextWindow {
        before: if clipped_left {
            format!("…{before_slice}")
        } else {
            before_slice
        },
        after: if clipped_right {
            format!("{after_slice}…")
        } else {
            after_slice
        },
        clipped_left,
        clipped_right,
    }
}

fn sanitized_with_cursor(raw: &str, cursor_byte: usize) -> (String, usize) {
    let mut idx = cursor_byte.min(raw.len());
    while idx > 0 && !raw.is_char_boundary(idx) {
        idx -= 1;
    }
    let before = sanitize_single_line(&raw[..idx]);
    let after = sanitize_single_line(&raw[idx..]);
    let cursor = before.len();
    (format!("{before}{after}"), cursor)
}

/// Shared Open Folder / Create New project form fields reused by both the
/// standalone Add Project modal and the desktop onboarding dialog.
pub(crate) fn render_new_project_form_fields(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let modal = &app.state.new_project_modal;
    let mode = modal.mode;
    let focus = modal.focus;
    let name_focused = focus == NewProjectField::Name;
    let folder_focused = focus == NewProjectField::Folder;
    let name_empty = modal.name.is_empty();
    let folder_empty = modal.folder.is_empty();
    let (sanitized_name, name_cursor) =
        sanitized_with_cursor(&modal.name, modal.cursor_byte_offset(NewProjectField::Name));
    let (sanitized_folder, folder_cursor) = sanitized_with_cursor(
        &modal.folder,
        modal.cursor_byte_offset(NewProjectField::Folder),
    );
    let name_placeholder = if mode == NewProjectMode::CreateNew {
        "my-project".to_string()
    } else {
        "Optional project label…".to_string()
    };
    let folder_placeholder = if mode == NewProjectMode::CreateNew {
        "Parent directory…".to_string()
    } else {
        "Select or enter folder path…".to_string()
    };
    let name_window = (name_focused && !name_empty).then(|| {
        editable_text_window(&sanitized_name, name_cursor, NEW_PROJECT_NAME_VISIBLE_CHARS)
    });
    let folder_window = (folder_focused && !folder_empty).then(|| {
        editable_text_window(
            &sanitized_folder,
            folder_cursor,
            NEW_PROJECT_FOLDER_VISIBLE_CHARS,
        )
    });
    let folder_elided = (!folder_focused && !folder_empty).then(|| {
        elide_path_middle(
            &app.state.shown_name(&sanitized_folder),
            NEW_PROJECT_FOLDER_VISIBLE_CHARS,
        )
    });
    let folder_tooltip = (!folder_empty).then(|| app.state.shown_name(&sanitized_folder));
    let expand_preview = folder_focused || (mode == NewProjectMode::CreateNew && name_focused);
    let preview_info = modal.target_path().map(|p| {
        let label = if mode == NewProjectMode::CreateNew {
            "Creates"
        } else {
            "Opens"
        };
        let target_str = app
            .state
            .shown_name(&sanitize_single_line(&p.to_string_lossy()));
        let full = format!("{label}: {target_str}");
        let display = if expand_preview {
            full.clone()
        } else {
            format!(
                "{label}: {}",
                elide_path_middle(&target_str, NEW_PROJECT_PREVIEW_VISIBLE_CHARS)
            )
        };
        (display, full)
    });
    let init_git = modal.init_git;
    let error_msg = modal.error.clone();

    div()
        .flex()
        .flex_col()
        .gap_3()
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
                                tokens.text_secondary
                            },
                        ))
                        .child("Open existing folder")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.new_project_modal.mode = NewProjectMode::OpenExisting;
                            app.state
                                .new_project_modal
                                .set_focus(NewProjectField::Folder);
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
                        .text_color(ThemeTokens::color(if mode == NewProjectMode::CreateNew {
                            tokens.text_primary
                        } else {
                            tokens.text_secondary
                        }))
                        .child("Create new project")
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.new_project_modal.mode = NewProjectMode::CreateNew;
                            app.state.new_project_modal.set_focus(NewProjectField::Name);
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
                        .border_color(ThemeTokens::color(if name_focused {
                            tokens.border_focus
                        } else {
                            tokens.border_hairline
                        }))
                        .bg(ThemeTokens::color(tokens.bg_canvas))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .text_xs()
                        .text_color(ThemeTokens::color(if name_empty {
                            tokens.text_secondary
                        } else {
                            tokens.text_primary
                        }))
                        .when_some(name_window, |row, win| {
                            row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .when(!win.before.is_empty(), |el| el.child(win.before))
                                    .child(caret_bar(app.caret_visible, 13.0, tokens))
                                    .when(!win.after.is_empty(), |el| el.child(win.after)),
                            )
                        })
                        .when(name_empty, |row| {
                            row.when(name_focused, |r| {
                                r.child(caret_bar(app.caret_visible, 13.0, tokens))
                            })
                            .child(div().min_w_0().truncate().child(name_placeholder))
                        })
                        .when(!name_focused && !name_empty, |row| {
                            row.child(div().min_w_0().truncate().child(sanitized_name))
                        })
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.new_project_modal.set_focus(NewProjectField::Name);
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
                                .border_color(ThemeTokens::color(if folder_focused {
                                    tokens.border_focus
                                } else {
                                    tokens.border_hairline
                                }))
                                .bg(ThemeTokens::color(tokens.bg_canvas))
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .text_xs()
                                .text_color(ThemeTokens::color(if folder_empty {
                                    tokens.text_secondary
                                } else {
                                    tokens.text_primary
                                }))
                                .when_some(folder_tooltip, |el, full| {
                                    el.tooltip(text_tooltip(full, tokens))
                                })
                                .when_some(folder_window, |row, win| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .min_w_0()
                                            .whitespace_nowrap()
                                            .when(!win.before.is_empty(), |el| el.child(win.before))
                                            .child(caret_bar(app.caret_visible, 13.0, tokens))
                                            .when(!win.after.is_empty(), |el| el.child(win.after)),
                                    )
                                })
                                .when(folder_empty, |row| {
                                    row.when(folder_focused, |r| {
                                        r.child(caret_bar(app.caret_visible, 13.0, tokens))
                                    })
                                    .child(div().min_w_0().truncate().child(folder_placeholder))
                                })
                                .when_some(folder_elided, |row, display| {
                                    row.child(div().min_w_0().truncate().child(display))
                                })
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.state
                                        .new_project_modal
                                        .set_focus(NewProjectField::Folder);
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
                                .child(lucide_icon(Icon::FolderOpen, 13.0, tokens.text_secondary))
                                .child("Browse…")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    app.browse_new_project_folder(cx);
                                })),
                        ),
                )
                .when_some(preview_info, |col, (display, full)| {
                    col.child(
                        div()
                            .id("new-project-target-preview")
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .tooltip(text_tooltip(full, tokens))
                            .when(!expand_preview, Styled::truncate)
                            .child(display),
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
                            .child(lucide_icon(Icon::GitBranch, 13.0, tokens.text_secondary))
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
                                tokens.text_secondary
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
                    .child(app.state.shown(&sanitize_single_line(&err))),
            )
        })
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
                    .child(render_new_project_form_fields(app, tokens, cx))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{NewProjectModalState, strip_windows_verbatim_prefix};
    use std::path::PathBuf;

    #[test]
    fn elide_path_middle_preserves_windows_drive_and_distinguishing_tails() {
        let a = r"C:\Users\Developer\Workspaces\Organization\LongProjectGroup\Service\alpha";
        let b = r"C:\Users\Developer\Workspaces\Organization\LongProjectGroup\Service\beta";
        let ea = elide_path_middle(a, 40);
        let eb = elide_path_middle(b, 40);
        assert!(ea.starts_with(r"C:\…\"), "unexpected prefix: {ea}");
        assert!(eb.starts_with(r"C:\…\"), "unexpected prefix: {eb}");
        assert!(ea.ends_with(r"\alpha"), "lost leaf segment: {ea}");
        assert!(eb.ends_with(r"\beta"), "lost leaf segment: {eb}");
        assert_ne!(ea, eb);
        assert!(ea.chars().count() <= 40);
        assert!(eb.chars().count() <= 40);
    }

    #[test]
    fn elide_path_middle_preserves_unc_share_and_handles_spaces_unicode() {
        let a =
            r"\\fileserver\engineering-share\teams\platform\monorepo\日本語 プロジェクト\sibling-a";
        let b =
            r"\\fileserver\engineering-share\teams\platform\monorepo\日本語 プロジェクト\sibling-b";
        let ea = elide_path_middle(a, 54);
        let eb = elide_path_middle(b, 54);
        assert!(
            ea.starts_with(r"\\fileserver\engineering-share\…\"),
            "unexpected UNC prefix: {ea}"
        );
        assert!(ea.ends_with(r"\sibling-a"), "lost UNC leaf: {ea}");
        assert!(eb.ends_with(r"\sibling-b"), "lost UNC leaf: {eb}");
        assert_ne!(ea, eb);
        assert!(ea.chars().count() <= 54);
        assert!(eb.chars().count() <= 54);
    }

    #[test]
    fn elide_path_middle_handles_single_oversized_segment_with_unicode() {
        let path = r"C:\super-long-日本語-folder-name-with-spaces-and-more-characters-here";
        let elided = elide_path_middle(path, 24);
        assert!(elided.starts_with(r"C:\…\"), "unexpected: {elided}");
        assert!(elided.ends_with("here"), "expected tail chars: {elided}");
        assert!(elided.chars().count() <= 24);
    }

    #[test]
    fn editable_text_window_follows_caret_at_home_middle_and_end() {
        let text = r"C:\Users\Developer\Workspaces\日本語 プロジェクト\services\my-awesome-app";
        let home = editable_text_window(text, 0, 28);
        assert_eq!(home.before, "");
        assert!(!home.clipped_left);
        assert!(home.clipped_right);
        assert!(home.after.starts_with(r"C:\Users\"));
        assert!(home.after.ends_with('…'));

        let mid_byte = text.find("日本語").expect("utf8 marker");
        let mid = editable_text_window(text, mid_byte, 28);
        assert!(mid.clipped_left);
        assert!(mid.clipped_right);
        assert!(mid.before.starts_with('…'));
        assert!(mid.after.starts_with("日本語"));
        assert!(mid.after.ends_with('…'));

        let end = editable_text_window(text, text.len(), 28);
        assert!(end.clipped_left);
        assert!(!end.clipped_right);
        assert!(end.before.starts_with('…'));
        assert!(end.before.ends_with("my-awesome-app"));
        assert_eq!(end.after, "");
    }

    #[test]
    fn new_project_modal_cursor_navigation_and_utf8_safety() {
        let mut modal = NewProjectModalState::default();
        modal.open_for_mode("", NewProjectMode::OpenExisting);
        modal.insert_str("C:\\café\\app");
        assert_eq!(
            modal.cursor_byte_offset(NewProjectField::Folder),
            modal.folder.len()
        );

        // Move home, right past "C:\\café", insert suffix, verify caret & intact UTF-8.
        modal.move_home();
        assert_eq!(modal.cursor_byte_offset(NewProjectField::Folder), 0);
        for _ in 0..7 {
            modal.move_right();
        }
        modal.insert_str("-2");
        assert_eq!(modal.folder, "C:\\café-2\\app");

        // Backspace removes '2', delete removes '\\'.
        modal.backspace();
        assert_eq!(modal.folder, "C:\\café-\\app");
        modal.delete();
        assert_eq!(modal.folder, "C:\\café-app");

        // Mid-codepoint cursor is clamped down safely.
        modal.folder_cursor = Some(7); // inside 'é' (bytes 6..8)
        assert_eq!(modal.cursor_byte_offset(NewProjectField::Folder), 6);
        modal.move_end();
        assert_eq!(
            modal.cursor_byte_offset(NewProjectField::Folder),
            modal.folder.len()
        );

        // Rendering a window never mutates modal.folder.
        let before = modal.folder.clone();
        let _ = editable_text_window(&modal.folder, 0, 6);
        let _ = elide_path_middle(&modal.folder, 8);
        assert_eq!(modal.folder, before);
    }

    #[test]
    fn new_project_target_path_and_verbatim_prefix_strip() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\dev\repo"),
            r"C:\Users\dev\repo"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\fileserver\share\team\repo"),
            r"\\fileserver\share\team\repo"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\fileserver\share\team\repo"),
            r"\\fileserver\share\team\repo"
        );

        let mut modal = NewProjectModalState::default();
        modal.open_for_mode("", NewProjectMode::OpenExisting);
        modal.folder = r"\\fileserver\engineering-share\日本語 プロジェクト\alpha".to_string();
        assert_eq!(
            modal.target_path(),
            Some(PathBuf::from(
                r"\\fileserver\engineering-share\日本語 プロジェクト\alpha"
            ))
        );

        modal.mode = NewProjectMode::CreateNew;
        modal.name = "new app".to_string();
        assert_eq!(
            modal.target_path(),
            Some(
                PathBuf::from(r"\\fileserver\engineering-share\日本語 プロジェクト\alpha")
                    .join("new app")
            )
        );
    }
}
