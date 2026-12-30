//! The popover of the checkout button: local branches and the worktree action.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::branch_picker::BranchPicker;
use crate::icons::{Icon, lucide_icon};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Animation, AnimationExt, BoxShadow, Context, FontWeight, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Styled, div, point, prelude::*, px, rgba,
};

const PICKER_W_PX: f32 = 300.0;
const LIST_MAX_H_PX: f32 = 208.0;
const NAME_CHARS: usize = 36;
/// Leaves room for "in a worktree".
const BUSY_NAME_CHARS: usize = 23;

/// gpui cuts overflowing text without a mark, and both ends of a branch name tell it apart.
fn elide_middle(name: &str, max: usize) -> String {
    let count = name.chars().count();
    if count <= max {
        return name.to_string();
    }
    let head: String = name.chars().take(max / 2).collect();
    let tail: String = name.chars().skip(count - (max - max / 2 - 1)).collect();
    format!("{head}…{tail}")
}

fn note(text: String, color: u32) -> gpui::Div {
    div()
        .px_3()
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
    let unavailable = list.and_then(|list| list.unavailable.clone());
    let head = list.and_then(|list| {
        list.current
            .as_ref()
            .map(|name| format!("on {}", sanitize_single_line(name)))
            .or_else(|| {
                list.detached_at
                    .as_ref()
                    .map(|commit| format!("Detached at {commit}"))
            })
    });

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
                .px_3()
                .py_0p5()
                .flex()
                .items_baseline()
                .gap_2()
                .text_size(px(font_size::TRIGGER))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(list.map_or_else(
                            || "Branches".to_string(),
                            |list| sanitize_single_line(&list.project),
                        )),
                )
                .when_some(head, |row, head| {
                    row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(ThemeTokens::color(tokens.text_muted))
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
        div().px_1p5().child(
            div()
                .px_2()
                .py_1()
                .rounded(px(radius::CONTROL))
                .bg(ThemeTokens::color(tokens.surface_input_subtle))
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(px(font_size::TRIGGER))
                .child(lucide_icon(Icon::Search, 12.0, tokens.text_muted))
                .when(query.is_empty(), |row| {
                    row.child(caret_bar(app.caret_visible, 12.5, tokens)).child(
                        div()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child("Search branches…"),
                    )
                })
                .when(!query.is_empty(), |row| {
                    row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(query.clone()),
                    )
                    .child(caret_bar(app.caret_visible, 12.5, tokens))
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
        let full_name = elsewhere
            .is_none()
            .then(|| sanitize_single_line(&branch.name))
            .filter(|name| name.chars().count() > room);
        rows = rows.child(
            div()
                .id(("branch-row", idx))
                .w_full()
                .flex_shrink_0()
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded(px(radius::ROW))
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(px(font_size::TRIGGER))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .when(idx == picker.selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .when(idx != picker.selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                })
                .child(div().w(px(12.0)).flex_shrink_0().when(current, |slot| {
                    slot.child(lucide_icon(Icon::Check, 12.0, tokens.text_primary))
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(elide_middle(&sanitize_single_line(&branch.name), room)),
                )
                .when_some(elsewhere, |el, path| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(font_size::CAPTION))
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child("in a worktree"),
                    )
                    .tooltip(text_tooltip(
                        format!(
                            "{} is checked out in {}",
                            sanitize_single_line(&branch.name),
                            app.state.shown_name(&sanitize_single_line(&path))
                        ),
                        tokens,
                    ))
                })
                .when_some(full_name, |el, name| el.tooltip(text_tooltip(name, tokens)))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.activate_branch_row(idx, cx);
                })),
        );
    }
    let empty = match list {
        None if picker.error.is_none() => Some("Reading local branches…"),
        Some(list) if list.branches.is_empty() => Some("No commits yet, so no branches."),
        Some(_) if matches.is_empty() => Some("No matching branches."),
        _ => None,
    };
    if let Some(text) = empty {
        card = card.child(note(text.to_string(), tokens.text_muted));
    } else {
        card = card.child(rows);
    }
    if list.is_some_and(|list| list.partial) {
        card = card.child(note(
            "Only the first 500 branches are listed.".to_string(),
            tokens.text_muted,
        ));
    }

    if list.is_some() {
        let action = matches.len();
        let blocked = list.is_some_and(|list| list.worktree_blocked.is_some());
        let color = if blocked {
            tokens.text_muted
        } else {
            tokens.text_primary
        };
        let (icon, label) = if picker.new_worktree {
            (Icon::ArrowLeft, "Back to branches")
        } else {
            (Icon::Plus, "Work in a New Worktree")
        };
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
                        .cursor_pointer()
                        .px_2()
                        .py_1()
                        .rounded(px(radius::ROW))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(color))
                        .when(action == picker.selected, |el| {
                            el.bg(ThemeTokens::color(tokens.surface_active_item))
                        })
                        .when(action != picker.selected, |el| {
                            el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                        })
                        .child(lucide_icon(icon, 12.0, color))
                        .child(label)
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.activate_branch_row(action, cx);
                        })),
                ),
        );
    }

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
