//! The popover of the checkout button: local branches and the worktree action.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::branch_picker::{BranchPicker, BranchRowTarget};
use crate::icons::{Icon, lucide_icon};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Animation, AnimationExt, BoxShadow, Context, FontWeight, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Styled, div, point, prelude::*, px, rgba,
};

const PICKER_W_PX: f32 = 272.0;
const LIST_MAX_H_PX: f32 = 196.0;
const HEADER_REPO_CHARS: usize = 16;
const HEADER_BRANCH_CHARS: usize = 16;
const NAME_CHARS: usize = 34;
/// Leaves room for "in a worktree".
const BUSY_NAME_CHARS: usize = 20;
/// Outer horizontal inset matching `px_1p5` (6px) wrapper + `px_2` (8px) row padding.
const CONTENT_INSET_X_PX: f32 = 14.0;

/// gpui cuts overflowing text without a mark, so keep a shorter prefix and preserve
/// the distinguishing suffix of long branch names.
fn elide_middle(name: &str, max: usize) -> String {
    let count = name.chars().count();
    if count <= max {
        return name.to_string();
    }
    if max <= 1 {
        return "…".to_string();
    }
    let head_len = (max * 2 / 5).max(1);
    let tail_len = max.saturating_sub(head_len + 1);
    let head: String = name.chars().take(head_len).collect();
    let tail: String = name.chars().skip(count - tail_len).collect();
    format!("{head}…{tail}")
}

fn note(text: String, color: u32) -> gpui::Div {
    div()
        .px(px(CONTENT_INSET_X_PX))
        .py_1()
        .text_size(px(font_size::CAPTION))
        .text_color(ThemeTokens::color(color))
        .child(text)
}

pub(super) fn render_branch_picker(
    app: &ZealGuiApp,
    picker: &BranchPicker,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let list = picker.list.as_ref();
    let scope = picker.scope.clone();
    let unavailable = list.and_then(|list| list.unavailable.clone());
    let project = list.map_or_else(
        || "Branches".to_string(),
        |list| {
            app.state.shown_project(
                &app.state.workspace_root,
                &sanitize_single_line(&list.project),
            )
        },
    );
    let project_label = if list.is_some() {
        elide_middle(&project, HEADER_REPO_CHARS)
    } else {
        project.clone()
    };
    let (head, head_tooltip) = match list {
        Some(list) => {
            if let Some(name) = list.current.as_ref() {
                let clean = sanitize_single_line(name);
                (
                    Some(format!("on {}", elide_middle(&clean, HEADER_BRANCH_CHARS))),
                    Some(format!("{project} on {clean}")),
                )
            } else if let Some(commit) = list.detached_at.as_ref() {
                let clean = sanitize_single_line(commit);
                (
                    Some(format!("Detached at {clean}")),
                    Some(format!("{project} · Detached at {clean}")),
                )
            } else {
                (None, Some(project.clone()))
            }
        }
        None => (None, None),
    };

    let mut card = div()
        .id("branch-picker")
        .occlude()
        .w(px(PICKER_W_PX))
        .py_1p5()
        .rounded(px(radius::POPOVER))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_subtle))
        .bg(ThemeTokens::color(tokens.popover_bg()))
        .shadow(vec![BoxShadow {
            color: rgba(0x0000_0052).into(),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(0.0),
        }])
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_app, _ev: &MouseDownEvent, _w, cx| cx.stop_propagation()),
        )
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .id("branch-picker-header")
                .w_full()
                .min_w_0()
                .px(px(CONTENT_INSET_X_PX))
                .py_0p5()
                .flex()
                .items_baseline()
                .gap_1p5()
                .overflow_hidden()
                .text_size(px(font_size::TRIGGER))
                .when_some(head_tooltip, |row, tip| {
                    row.tooltip(text_tooltip(tip, tokens))
                })
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(project_label),
                )
                .when_some(head, |row, head| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .truncate()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(head),
                    )
                }),
        );

    if let Some(reason) = unavailable {
        card = card.child(note(
            app.state.shown(&sanitize_single_line(&reason)),
            tokens.text_secondary,
        ));
        return finish(app, card);
    }

    let query = sanitize_single_line(&picker.query);
    card = card.child(
        div().w_full().min_w_0().px_1p5().child(
            div()
                .w_full()
                .min_w_0()
                .px_2()
                .py_1()
                .rounded(px(radius::CONTROL))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.surface_input_subtle))
                .flex()
                .items_center()
                .gap_1p5()
                .overflow_hidden()
                .text_size(px(font_size::TRIGGER))
                .child(
                    div()
                        .w(px(12.0))
                        .h(px(12.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(lucide_icon(Icon::Search, 12.0, tokens.text_muted)),
                )
                .when(query.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .child(caret_bar(app.caret_visible, 12.5, tokens))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child("Search branches…"),
                            ),
                    )
                })
                .when(!query.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child(query.clone()),
                            )
                            .child(caret_bar(app.caret_visible, 12.5, tokens)),
                    )
                }),
        ),
    );

    if picker.new_worktree {
        let dirty = list.is_some_and(|list| list.dirty);
        card = card.child(note(
            if dirty {
                "Choose where the worktree starts. Uncommitted changes stay here.".to_string()
            } else {
                "Choose the branch the worktree starts from.".to_string()
            },
            tokens.text_secondary,
        ));
    } else if let Some(reason) = list.and_then(|list| list.switch_blocked.as_ref())
        && picker.error.as_ref() != Some(reason)
    {
        card = card.child(note(
            app.state.shown(&sanitize_single_line(reason)),
            tokens.text_secondary,
        ));
    }
    if let Some(error) = &picker.error {
        card = card.child(note(
            app.state.shown(&sanitize_single_line(error)),
            tokens.warning,
        ));
    }

    let matches = picker.matches();
    let mut rows = div()
        .id("branch-picker-list")
        .track_scroll(&app.branch_picker_scroll)
        .w_full()
        .min_w_0()
        .max_h(px(LIST_MAX_H_PX))
        .overflow_y_scroll()
        .px_1p5()
        .flex()
        .flex_col()
        .gap(px(1.0));
    for (idx, branch) in matches.iter().enumerate() {
        let current = list.is_some_and(|list| list.current.as_ref() == Some(&branch.name));
        let elsewhere = branch.worktree_path.clone();
        let room = if elsewhere.is_some() {
            BUSY_NAME_CHARS
        } else {
            NAME_CHARS
        };
        let clean_name = sanitize_single_line(&branch.name);
        let full_name = elsewhere
            .is_none()
            .then(|| clean_name.clone())
            .filter(|name| name.chars().count() > room);
        let row_scope = scope.clone();
        let row_name = branch.name.clone();
        rows = rows.child(
            div()
                .id(("branch-row", idx))
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded(px(radius::ROW))
                .flex()
                .items_center()
                .gap_1p5()
                .overflow_hidden()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .when(idx == picker.selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .when(idx != picker.selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
                .child(
                    div()
                        .w(px(12.0))
                        .h(px(12.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(current, |slot| {
                            slot.child(lucide_icon(Icon::Check, 12.0, tokens.text_primary))
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .truncate()
                        .child(elide_middle(&clean_name, room)),
                )
                .when_some(elsewhere, |el, path| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("in a worktree"),
                    )
                    .tooltip(text_tooltip(
                        format!(
                            "{clean_name} is checked out in {}",
                            app.state.shown_name(&sanitize_single_line(&path))
                        ),
                        tokens,
                    ))
                })
                .when_some(full_name, |el, name| el.tooltip(text_tooltip(name, tokens)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.activate_branch_target(
                        &row_scope,
                        BranchRowTarget::Branch(row_name.clone()),
                        cx,
                    );
                })),
        );
    }
    let empty = match list {
        None if picker.error.is_none() => Some("Reading local branches…"),
        Some(list) if list.branches.is_empty() => Some("No commits yet, so no branches."),
        Some(_) if matches.is_empty() => Some("No matching branches."),
        _ => None,
    };
    if list.is_none() && picker.error.is_none() {
        card = card.child(
            div().px(px(CONTENT_INSET_X_PX)).py_1().child(
                crate::views::Loading::inline(
                    "Reading local branches…",
                    tokens,
                    app.state.appearance.reduced_motion,
                )
                .key("branch-picker-loading")
                .text_size(font_size::CAPTION),
            ),
        );
    } else if let Some(text) = empty {
        card = card.child(note(text.to_string(), tokens.text_secondary));
    } else {
        card = card.child(rows);
    }
    if list.is_some_and(|list| list.partial) {
        card = card.child(note(
            "Only the first 500 branches are listed.".to_string(),
            tokens.text_muted,
        ));
    }

    let action = matches.len();
    let ready = list.is_some();
    let blocked = list.is_some_and(|list| list.worktree_blocked.is_some());
    let color = if !ready || blocked {
        tokens.text_muted
    } else {
        tokens.text_primary
    };
    let (icon, label) = if picker.new_worktree {
        (Icon::ArrowLeft, "Back to branches")
    } else {
        (Icon::Plus, "Work in a New Worktree")
    };
    let action_scope = scope;
    card = card.child(
        div()
            .mt_1()
            .pt_1()
            .px_1p5()
            .border_t_1()
            .border_color(ThemeTokens::color(tokens.border_subtle))
            .child(
                div()
                    .id("branch-picker-worktree")
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::ROW))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .overflow_hidden()
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(color))
                    .when(ready && action == picker.selected, |el| {
                        el.bg(ThemeTokens::color(tokens.surface_active_item))
                    })
                    .when(ready, |el| {
                        el.cursor_pointer()
                            .when(action != picker.selected, |el| {
                                el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                            })
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.activate_branch_target(
                                    &action_scope,
                                    BranchRowTarget::WorktreeAction,
                                    cx,
                                );
                            }))
                    })
                    .child(
                        div()
                            .w(px(12.0))
                            .h(px(12.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(lucide_icon(icon, 12.0, color)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .truncate()
                            .child(label),
                    ),
            ),
    );

    finish(app, card)
}

fn finish(app: &ZealGuiApp, card: gpui::Stateful<gpui::Div>) -> impl IntoElement {
    card.with_animation(
        "branch-picker-enter",
        Animation::new(popup_duration(app.state.appearance.reduced_motion))
            .with_easing(ease_out_cubic),
        |card, delta| card.opacity(delta),
    )
}
