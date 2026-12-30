//! Plugins & Connections popup modal (`HubOrigin::Sidebar`, `Palette`, `Settings`).
//!
//! Renders the shared [`crate::connections::ConnectionsHubState`] snapshot with
//! a searchable grouped list, in-place detail view, prerequisite setup checks,
//! and explicit confirmations for Connect, Disconnect, Remove Global Server,
//! and dirty Settings conflicts.

use crate::actions::sanitize_single_line;
use crate::anim::{ease_out_cubic, popup_duration};
use crate::connections::{HubConfirmation, HubFocus};
use crate::icons::{Icon, lucide_icon};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp, caret_bar};
use gpui::{
    Animation, AnimationExt, ClipboardItem, Context, FontWeight, IntoElement, MouseButton,
    ParentElement, Styled, div, prelude::*, px,
};
use zeal_protocol::{
    ConnectionAccessHint, ConnectionAction, ConnectionEntry, ConnectionHealth,
    ConnectionMembership, ConnectionMutation, ConnectionRequirementKind,
    ConnectionRequirementStatus, ConnectionSourceKind, ExtensionScope,
};

pub(super) fn source_label(source: ConnectionSourceKind) -> &'static str {
    match source {
        ConnectionSourceKind::BuiltinPreset => "Built-in preset",
        ConnectionSourceKind::InstalledPlugin => "Installed plugin",
        ConnectionSourceKind::GlobalMcp => "Global MCP",
        ConnectionSourceKind::ProjectMcp => "Project MCP",
        ConnectionSourceKind::InvalidPlugin => "Invalid manifest",
    }
}

pub(super) fn scope_label(scope: ExtensionScope) -> &'static str {
    match scope {
        ExtensionScope::Global => "Global",
        ExtensionScope::Plugin => "Plugin",
        ExtensionScope::Project => "Project",
    }
}

pub(super) fn health_meta(
    health: ConnectionHealth,
    tokens: &ThemeTokens,
) -> (Icon, &'static str, u32, u32) {
    match health {
        ConnectionHealth::Ready => (
            Icon::Check,
            "Ready",
            tokens.status_ready_bg,
            tokens.status_ready_text,
        ),
        ConnectionHealth::Starting => (
            Icon::Activity,
            "Starting",
            tokens.accent_soft,
            tokens.accent_text,
        ),
        ConnectionHealth::Idle => (
            Icon::Clock,
            "Idle",
            tokens.surface_subtle,
            tokens.text_secondary,
        ),
        ConnectionHealth::NeedsSetup => (
            Icon::KeyRound,
            "Needs setup",
            tokens.status_warning_bg,
            tokens.warning,
        ),
        ConnectionHealth::Failed => (
            Icon::TriangleExclamationPoint,
            "Failed",
            tokens.status_danger_bg,
            tokens.danger,
        ),
        ConnectionHealth::Restricted => (
            Icon::ShieldExclamationPoint,
            "Restricted",
            tokens.status_warning_bg,
            tokens.warning,
        ),
        ConnectionHealth::Invalid => (
            Icon::TriangleExclamationPoint,
            "Invalid",
            tokens.status_danger_bg,
            tokens.danger,
        ),
    }
}

/// Renders a status badge pairing an icon with explicit words (`UI_STYLE.md`).
pub(super) fn health_badge(health: ConnectionHealth, tokens: &ThemeTokens) -> impl IntoElement {
    let (icon, label, bg, fg) = health_meta(health, tokens);
    div()
        .flex_shrink_0()
        .px_2()
        .py(px(2.0))
        .rounded_full()
        .bg(ThemeTokens::color(bg))
        .flex()
        .items_center()
        .gap_1()
        .child(lucide_icon(icon, 11.0, fg))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ThemeTokens::color(fg))
                .child(label),
        )
}

fn access_label(access: ConnectionAccessHint) -> &'static str {
    match access {
        ConnectionAccessHint::ReadOnly => "Read-only",
        ConnectionAccessHint::LocalProcess => "Local program",
        ConnectionAccessHint::RemoteEndpoint => "Remote endpoint",
    }
}

fn access_explanation(entry: &ConnectionEntry) -> &'static str {
    match entry.access {
        ConnectionAccessHint::ReadOnly => {
            "Read-only access. Enabling this connection does not grant write permissions or revoke vendor access on disconnect."
        }
        ConnectionAccessHint::LocalProcess => {
            "Local server can run a program on your computer as your user account. Zeal does not start it while browsing."
        }
        ConnectionAccessHint::RemoteEndpoint => {
            "Connects to a remote endpoint using your configured references. Zeal does not probe the endpoint while browsing."
        }
    }
}

fn action_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<String>,
    primary: bool,
    danger: bool,
    disabled: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let (bg, fg, hover_bg) = if disabled {
        (
            tokens.surface_subtle,
            tokens.text_secondary,
            tokens.surface_subtle,
        )
    } else if danger {
        (tokens.danger, tokens.bg_canvas, tokens.danger)
    } else if primary {
        (tokens.accent, tokens.bg_canvas, tokens.accent)
    } else {
        (
            tokens.surface_subtle,
            tokens.text_primary,
            tokens.surface_active_item,
        )
    };
    div()
        .id(id)
        .flex_shrink_0()
        .px_2p5()
        .py_1()
        .rounded(px(radius::CONTROL))
        .bg(ThemeTokens::color(bg))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(ThemeTokens::color(hover_bg)))
        })
        .when(disabled, |el| el.opacity(0.6))
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(font_size::TRIGGER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(fg))
        .child(label.into())
}

fn icon_action_button(
    id: impl Into<gpui::ElementId>,
    icon: Icon,
    label: &'static str,
    disabled: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .px_2()
        .py_1()
        .rounded(px(radius::CONTROL))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .bg(ThemeTokens::color(tokens.surface_subtle))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_active_item)))
        })
        .when(disabled, |el| el.opacity(0.6))
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(font_size::TRIGGER))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ThemeTokens::color(tokens.text_primary))
        .child(lucide_icon(icon, 12.5, tokens.text_secondary))
        .child(label)
}

pub(crate) fn render_connections_modal(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> Option<impl IntoElement> {
    let hub = &app.state.connections;
    if !hub.open {
        return None;
    }
    let dur = popup_duration(app.state.appearance.reduced_motion);
    let has_confirmation = hub.confirmation.is_some();

    let body = if hub.detail_open {
        render_detail_view(app, tokens, cx).into_any_element()
    } else {
        render_list_view(app, tokens, cx).into_any_element()
    };

    Some(
        div()
            .id("connections-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .p_4()
            .bg(ThemeTokens::color(tokens.modal_backdrop))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _ev, _w, cx| {
                    app.close_connections_hub(cx);
                }),
            )
            .child(
                div()
                    .id("connections-dialog")
                    .relative()
                    .w_full()
                    .max_w(px(680.0))
                    .h_full()
                    .max_h(px(620.0))
                    .overflow_hidden()
                    .rounded(px(radius::MODAL))
                    .border_1()
                    .border_color(ThemeTokens::color(tokens.border_subtle))
                    .bg(ThemeTokens::color(tokens.surface_raised))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                        cx.stop_propagation();
                    })
                    .child(body)
                    .when(has_confirmation, |dlg| {
                        dlg.child(render_confirmation_overlay(app, tokens, cx))
                    })
                    .with_animation(
                        "connections-dialog-enter",
                        Animation::new(dur).with_easing(ease_out_cubic),
                        |el, delta| el.opacity(delta).mt(px((1.0 - delta) * 8.0)),
                    ),
            )
            .with_animation(
                "connections-backdrop-enter",
                Animation::new(dur).with_easing(ease_out_cubic),
                |el, delta| el.opacity(delta),
            ),
    )
}

fn render_list_view(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let hub = &app.state.connections;
    let query = hub.query.clone();
    let search_focused = hub.focus == HubFocus::Search && hub.confirmation.is_none();
    let loading = hub.loading;
    let mutating = hub.mutating;
    let saved_refresh_needed = hub.saved_refresh_needed;
    let error = hub.error.clone();
    let info_note = hub.info_note.clone();
    let announcement = hub.announcement.clone();
    let plugins_dir_hint = hub.plugins_dir_hint.clone();

    let groups = hub.filtered_groups();
    let connected_count = groups.connected.len();
    let available_count = groups.available.len();
    let workspace_count = groups.workspace.len();
    let attention_count = groups.needs_attention.len();
    let visible_total = connected_count + available_count + workspace_count + attention_count;
    let has_any_entries = !hub.entries.is_empty();
    let only_connected = has_any_entries
        && query.trim().is_empty()
        && connected_count > 0
        && available_count == 0
        && workspace_count == 0
        && attention_count == 0;

    let mut scroll = div()
        .id("connections-list-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_4()
        .py_3()
        .flex()
        .flex_col()
        .gap_4();

    if saved_refresh_needed {
        scroll = scroll.child(
            div()
                .px_3()
                .py_2()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.status_warning_bg))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.warning))
                        .child(lucide_icon(
                            Icon::TriangleExclamationPoint,
                            13.0,
                            tokens.warning,
                        ))
                        .child("Saved, refresh needed"),
                )
                .child(
                    action_button(
                        "connections-retry-refresh",
                        "Retry refresh",
                        false,
                        false,
                        loading,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.retry_connections_refresh(cx);
                    })),
                ),
        );
    }

    if let Some(err) = error.filter(|_| !saved_refresh_needed) {
        scroll = scroll.child(
            div()
                .px_3()
                .py_2()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.status_danger_bg))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_xs()
                        .text_color(ThemeTokens::color(tokens.danger))
                        .child(lucide_icon(
                            Icon::TriangleExclamationPoint,
                            13.0,
                            tokens.danger,
                        ))
                        .child(sanitize_single_line(&err)),
                )
                .when(!mutating, |el| {
                    el.child(
                        action_button(
                            "connections-retry-btn",
                            "Retry",
                            false,
                            false,
                            loading,
                            tokens,
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.retry_connections_refresh(cx);
                        })),
                    )
                }),
        );
    }

    if let Some(note) = info_note {
        scroll = scroll.child(
            div()
                .px_3()
                .py_2()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.status_ready_bg))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.status_ready_text))
                .child(sanitize_single_line(&note)),
        );
    }

    if let Some(msg) = announcement {
        scroll = scroll.child(
            div()
                .px_3()
                .py_1p5()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.accent_soft))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.accent_text))
                .child(sanitize_single_line(&msg)),
        );
    }

    if loading && !hub.has_snapshot {
        scroll = scroll.child(
            div()
                .py_8()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(super::Loading::new(
                    "Loading plugins and connections…",
                    32.,
                    tokens,
                    app.state.appearance.reduced_motion,
                )),
        );
    } else if !has_any_entries {
        scroll = scroll.child(
            div()
                .py_8()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(lucide_icon(Icon::Puzzle, 18.0, tokens.text_secondary))
                .child("No plugins or connections found")
                .child(
                    action_button(
                        "connections-empty-refresh",
                        "Refresh",
                        false,
                        false,
                        loading,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.refresh_connections_hub(cx);
                    })),
                ),
        );
    } else if visible_total == 0 {
        scroll = scroll.child(
            div()
                .py_8()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(format!(
                    "No matches for \"{}\"",
                    sanitize_single_line(&query)
                ))
                .child(
                    action_button(
                        "connections-clear-empty",
                        "Clear search",
                        false,
                        false,
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.connections.set_query(String::new());
                        app.state.connections.focus = HubFocus::Search;
                        cx.notify();
                    })),
                ),
        );
    } else {
        let mut row_uid = 0usize;
        scroll = scroll.child(render_group_section(
            "Connected",
            &groups.connected,
            &mut row_uid,
            app,
            tokens,
            cx,
        ));
        scroll = scroll.child(render_group_section(
            "Available",
            &groups.available,
            &mut row_uid,
            app,
            tokens,
            cx,
        ));
        if !groups.workspace.is_empty() {
            scroll = scroll.child(render_group_section(
                "Workspace connections · current project",
                &groups.workspace,
                &mut row_uid,
                app,
                tokens,
                cx,
            ));
        }
        if !groups.needs_attention.is_empty() {
            scroll = scroll.child(render_group_section(
                "Needs attention",
                &groups.needs_attention,
                &mut row_uid,
                app,
                tokens,
                cx,
            ));
        }
        if only_connected {
            scroll = scroll.child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("No additional plugins"),
            );
        }
    }

    let footer_hint = match plugins_dir_hint {
        Some(dir) if !dir.trim().is_empty() => format!(
            "Local manifests read from {}. Click Refresh after adding or editing files.",
            sanitize_single_line(&dir)
        ),
        _ => "Click Refresh after adding or editing local plugin manifests.".to_string(),
    };

    div()
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .min_h_0()
        // Header
        .child(
            div()
                .flex_shrink_0()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(lucide_icon(Icon::Puzzle, 16.0, tokens.accent_text))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child("Plugins & Connections"),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            icon_action_button(
                                "connections-refresh-btn",
                                Icon::RotateCcw,
                                "Refresh",
                                loading,
                                tokens,
                            )
                            .on_click(cx.listener(
                                |app, _ev, _w, cx| {
                                    app.refresh_connections_hub(cx);
                                },
                            )),
                        )
                        .child(
                            icon_action_button(
                                "connections-close-btn",
                                Icon::X,
                                "Close",
                                false,
                                tokens,
                            )
                            .on_click(cx.listener(
                                |app, _ev, _w, cx| {
                                    app.close_connections_hub(cx);
                                },
                            )),
                        ),
                ),
        )
        // Search row
        .child(
            div().flex_shrink_0().px_4().pt_3().pb_2().child(
                div()
                    .id("connections-search-input")
                    .cursor_text()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .rounded(px(radius::CONTROL))
                    .border_1()
                    .border_color(ThemeTokens::color(if search_focused {
                        tokens.accent
                    } else {
                        tokens.border_subtle
                    }))
                    .bg(ThemeTokens::color(tokens.surface_input_subtle))
                    .flex()
                    .items_center()
                    .gap_2()
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.connections.focus = HubFocus::Search;
                        cx.notify();
                    }))
                    .child(lucide_icon(Icon::Search, 14.0, tokens.text_secondary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .text_size(px(font_size::BASE))
                            .text_color(ThemeTokens::color(if query.is_empty() {
                                tokens.text_secondary
                            } else {
                                tokens.text_primary
                            }))
                            .when(search_focused && query.is_empty(), |row| {
                                row.child(caret_bar(app.caret_visible, 14.0, tokens))
                            })
                            .child(div().min_w_0().truncate().child(if query.is_empty() {
                                "Search plugins and connections…".to_string()
                            } else {
                                sanitize_single_line(&query)
                            }))
                            .when(search_focused && !query.is_empty(), |row| {
                                row.child(caret_bar(app.caret_visible, 14.0, tokens))
                            }),
                    )
                    .when(!query.is_empty(), |row| {
                        row.child(
                            div()
                                .id("connections-search-clear")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(radius::KEYCAP))
                                .hover(|s| s.bg(ThemeTokens::color(tokens.surface_subtle)))
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child("Clear")
                                .on_click(cx.listener(|app, _ev, _w, cx| {
                                    cx.stop_propagation();
                                    app.state.connections.set_query(String::new());
                                    app.state.connections.focus = HubFocus::Search;
                                    cx.notify();
                                })),
                        )
                    }),
            ),
        )
        // Scrolling list body
        .child(scroll)
        // Footer
        .child(
            div()
                .flex_shrink_0()
                .px_4()
                .py_2p5()
                .border_t_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(footer_hint),
        )
}

fn render_group_section(
    title: &str,
    entries: &[&ConnectionEntry],
    row_uid: &mut usize,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let selected_key = app.state.connections.selected_key.as_ref();
    let list_focused = app.state.connections.focus == HubFocus::List
        && app.state.connections.confirmation.is_none();

    let mut section = div().flex().flex_col().gap_1p5().child(
        div()
            .px_1()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .text_size(px(font_size::SECTION_HEADER))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(title.to_string()),
            )
            .child(
                div()
                    .px_1p5()
                    .rounded_full()
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_size(px(11.0))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(entries.len().to_string()),
            ),
    );

    if entries.is_empty() {
        return section.child(
            div()
                .px_3()
                .py_2()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("None"),
        );
    }

    for entry in entries {
        let uid = *row_uid;
        *row_uid += 1;
        let is_selected = selected_key == Some(&entry.key);
        let key_open = entry.key.clone();
        let key_btn = entry.key.clone();
        let primary_label = match entry.membership {
            ConnectionMembership::Connected => "Manage",
            ConnectionMembership::Available => "Connect",
            ConnectionMembership::Workspace | ConnectionMembership::NeedsAttention => "Details",
        };
        let is_connect = entry.membership == ConnectionMembership::Available;
        let row_meta = format!(
            "{} · {} · {}",
            source_label(entry.source),
            scope_label(entry.scope),
            access_label(entry.access)
        );

        section = section.child(
            div()
                .id(("connections-row", uid))
                .cursor_pointer()
                .w_full()
                .px_3()
                .py_2p5()
                .rounded(px(radius::ROW))
                .border_1()
                .border_color(ThemeTokens::color(if is_selected && list_focused {
                    tokens.accent
                } else if is_selected {
                    tokens.border_focus
                } else {
                    tokens.border_hairline
                }))
                .when(is_selected, |el| {
                    el.bg(ThemeTokens::color(tokens.surface_active_item))
                })
                .when(!is_selected, |el| {
                    el.hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
                })
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.connections.open_detail(key_open.clone());
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0))
                        .flex()
                        .flex_col()
                        .gap_0p5()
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
                                .child(health_badge(entry.health, tokens)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(row_meta),
                        ),
                )
                .child(
                    action_button(
                        ("connections-row-action", uid),
                        primary_label,
                        is_connect,
                        false,
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.state.connections.open_detail(key_btn.clone());
                        cx.notify();
                    })),
                ),
        );
    }

    section
}

fn render_detail_view(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let hub = &app.state.connections;
    let selected_entry = hub
        .selected_key
        .as_ref()
        .and_then(|key| hub.entry(key))
        .cloned();
    let Some(entry) = selected_entry else {
        return div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(ThemeTokens::color(tokens.border_hairline))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        icon_action_button(
                            "connections-detail-back",
                            Icon::ArrowLeft,
                            "Back",
                            false,
                            tokens,
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.state.connections.back_from_detail();
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_action_button(
                            "connections-detail-close",
                            Icon::X,
                            "Close",
                            false,
                            tokens,
                        )
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.close_connections_hub(cx);
                        })),
                    ),
            )
            .child(
                div()
                    .p_6()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child("This connection is no longer available."),
            )
            .into_any_element();
    };

    let checking_setup = hub.checking_setup;
    let mutating = hub.mutating;
    let setup_for_entry = hub
        .setup_check
        .as_ref()
        .filter(|(k, _, _, _)| k == &entry.key)
        .cloned();
    let active_session = app.state.active_session_id.clone();
    let error = hub.error.clone();
    let info_note = hub.info_note.clone();

    let mut content = div()
        .id("connections-detail-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_4()
        .py_3()
        .flex()
        .flex_col()
        .gap_4();

    if let Some(err) = error {
        content = content.child(
            div()
                .px_3()
                .py_2()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.status_danger_bg))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.danger))
                .child(sanitize_single_line(&err)),
        );
    }
    if let Some(note) = info_note {
        content = content.child(
            div()
                .px_3()
                .py_2()
                .rounded(px(radius::ROW))
                .bg(ThemeTokens::color(tokens.status_ready_bg))
                .text_xs()
                .text_color(ThemeTokens::color(tokens.status_ready_text))
                .child(sanitize_single_line(&note)),
        );
    }

    // Identity summary (wrapped, never clipped)
    content = content.child(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(sanitize_single_line(&entry.name)),
                    )
                    .child(health_badge(entry.health, tokens)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(source_label(entry.source))
                    .child("·")
                    .child(format!("{} scope", scope_label(entry.scope)))
                    .child("·")
                    .child(access_label(entry.access))
                    .child("·")
                    .child(format!("ID: {}", sanitize_single_line(&entry.key.id))),
            )
            .when_some(entry.purpose.clone(), |col, purpose| {
                col.child(
                    div()
                        .text_size(px(font_size::BASE))
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_single_line(&purpose)),
                )
            })
            .when_some(entry.detail.clone(), |col, detail| {
                col.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(radius::ROW))
                        .bg(ThemeTokens::color(
                            if entry.health == ConnectionHealth::Invalid
                                || entry.health == ConnectionHealth::Failed
                            {
                                tokens.status_danger_bg
                            } else {
                                tokens.surface_subtle
                            },
                        ))
                        .text_xs()
                        .text_color(ThemeTokens::color(
                            if entry.health == ConnectionHealth::Invalid
                                || entry.health == ConnectionHealth::Failed
                            {
                                tokens.danger
                            } else {
                                tokens.text_secondary
                            },
                        ))
                        .child(sanitize_single_line(&detail)),
                )
            }),
    );

    // Target & access explanation
    content = content.child(
        detail_card("Target & access", tokens)
            .when_some(entry.target.clone(), |card, target| {
                card.child(
                    div()
                        .text_xs()
                        .font_family(MONO_FONT)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_single_line(&target)),
                )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(access_explanation(&entry)),
            ),
    );

    // Mentions & copyable examples (never auto-sends a prompt)
    if !entry.mentions.is_empty() || !entry.example_mentions.is_empty() {
        let mut mentions_card = detail_card("Mentions in chat", tokens);
        if !entry.mentions.is_empty() {
            let mut chips = div().flex().flex_wrap().items_center().gap_1p5();
            for m in &entry.mentions {
                chips = chips.child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded(px(radius::KEYCAP))
                        .bg(ThemeTokens::color(tokens.surface_subtle))
                        .text_xs()
                        .font_family(MONO_FONT)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child(sanitize_single_line(m)),
                );
            }
            mentions_card = mentions_card.child(chips);
        }
        for (idx, ex) in entry.example_mentions.iter().enumerate() {
            let ex_clean = sanitize_single_line(ex);
            let ex_copy = ex_clean.clone();
            mentions_card = mentions_card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(radius::ROW))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .child(
                        div()
                            .text_xs()
                            .font_family(MONO_FONT)
                            .text_color(ThemeTokens::color(tokens.text_primary))
                            .child(ex_clean),
                    )
                    .child(
                        icon_action_button(
                            ("connections-copy-mention", idx),
                            Icon::Copy,
                            "Copy",
                            false,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(ex_copy.clone()));
                            app.state.connections.info_note =
                                Some(format!("Copied {ex_copy} to clipboard."));
                            cx.notify();
                        })),
                    ),
            );
        }
        content = content.child(mentions_card);
    }

    // Known tools
    let mut tools_card = detail_card("Known tools", tokens);
    if !entry.tools_discovered {
        tools_card = tools_card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("Tools not yet discovered (server has not started yet)."),
        );
    } else if entry.tools.is_empty() {
        tools_card = tools_card.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child("No tools reported."),
        );
    } else {
        let mut chips = div().flex().flex_wrap().gap_1p5();
        for tool in &entry.tools {
            chips = chips.child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded(px(radius::KEYCAP))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .text_xs()
                    .font_family(MONO_FONT)
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(sanitize_single_line(tool)),
            );
        }
        tools_card = tools_card.child(chips);
    }
    content = content.child(tools_card);

    // Setup requirements
    if !entry.requirements.is_empty() {
        let can_recheck = entry.scope != ExtensionScope::Project
            && entry.source != ConnectionSourceKind::InvalidPlugin;
        let recheck_key = entry.key.clone();
        let mut req_card = detail_card("Setup requirements", tokens).child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(
                    "Store credentials in your OS keychain using the CLI command below. Never paste tokens into chat or config.toml.",
                ),
        );

        for (idx, req) in entry.requirements.iter().enumerate() {
            let check_match = setup_for_entry.as_ref().and_then(|(_, checks, _, _)| {
                checks
                    .iter()
                    .find(|c| c.requirement.kind == req.kind && c.requirement.name == req.name)
            });
            let status_el = check_match.map(|c| {
                let (icon, label, bg, fg) = match c.status {
                    ConnectionRequirementStatus::Present => (
                        Icon::Check,
                        "Present",
                        tokens.status_ready_bg,
                        tokens.status_ready_text,
                    ),
                    ConnectionRequirementStatus::Missing => (
                        Icon::KeyRound,
                        "Missing",
                        tokens.status_warning_bg,
                        tokens.warning,
                    ),
                    ConnectionRequirementStatus::Unavailable => (
                        Icon::TriangleExclamationPoint,
                        "Keychain unavailable",
                        tokens.status_danger_bg,
                        tokens.danger,
                    ),
                };
                div()
                    .px_2()
                    .py(px(2.0))
                    .rounded_full()
                    .bg(ThemeTokens::color(bg))
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(lucide_icon(icon, 11.0, fg))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ThemeTokens::color(fg))
                            .child(label),
                    )
            });
            let detail_text = check_match
                .and_then(|c| c.detail.as_deref())
                .map(sanitize_single_line);

            let copy_cmd = match req.kind {
                ConnectionRequirementKind::Secret => Some(
                    req.setup_command
                        .clone()
                        .unwrap_or_else(|| format!("zeal auth set-secret {}", req.name)),
                ),
                ConnectionRequirementKind::Env => None,
            };
            let kind_label = match req.kind {
                ConnectionRequirementKind::Secret => "Secret",
                ConnectionRequirementKind::Env => "Env var",
            };

            req_card = req_card.child(
                div()
                    .px_2p5()
                    .py_2()
                    .rounded(px(radius::ROW))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(kind_label),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(MONO_FONT)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ThemeTokens::color(tokens.text_primary))
                                            .child(sanitize_single_line(&req.name)),
                                    ),
                            )
                            .when_some(status_el, |row, el| row.child(el)),
                    )
                    .when_some(copy_cmd, |col, cmd| {
                        let clean_cmd = sanitize_single_line(&cmd);
                        let copy_val = clean_cmd.clone();
                        col.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(clean_cmd),
                                )
                                .child(
                                    icon_action_button(
                                        ("connections-copy-setup", idx),
                                        Icon::Copy,
                                        "Copy",
                                        false,
                                        tokens,
                                    )
                                    .on_click(cx.listener(
                                        move |app, _ev, _w, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_val.clone(),
                                            ));
                                            app.state.connections.info_note = Some(
                                                "Copied setup command to clipboard.".to_string(),
                                            );
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                    })
                    .when_some(detail_text, |col, d| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(ThemeTokens::color(tokens.text_secondary))
                                .child(d),
                        )
                    }),
            );
        }

        if can_recheck {
            req_card = req_card.child(
                div().flex().items_center().justify_start().child(
                    icon_action_button(
                        "connections-recheck-setup",
                        Icon::RotateCcw,
                        if checking_setup {
                            "Checking…"
                        } else {
                            "Recheck setup"
                        },
                        checking_setup || mutating,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.recheck_connection_setup(recheck_key.clone(), cx);
                    })),
                ),
            );
        }
        content = content.child(req_card);
    }

    // Primary actions bar
    let mut actions_row = div()
        .flex_shrink_0()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_2();

    for action in &entry.actions {
        match action {
            ConnectionAction::Connect => {
                let key = entry.key.clone();
                actions_row = actions_row.child(
                    action_button(
                        "connections-action-connect",
                        "Connect",
                        true,
                        false,
                        mutating,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.state
                            .connections
                            .begin_confirmation(HubConfirmation::Connect { key: key.clone() });
                        cx.notify();
                    })),
                );
            }
            ConnectionAction::Disconnect => {
                let key = entry.key.clone();
                actions_row = actions_row.child(
                    action_button(
                        "connections-action-disconnect",
                        "Disconnect",
                        false,
                        true,
                        mutating,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.state.connections.begin_confirmation(
                            HubConfirmation::DisconnectPlugin { key: key.clone() },
                        );
                        cx.notify();
                    })),
                );
            }
            ConnectionAction::RemoveGlobalServer => {
                let key = entry.key.clone();
                actions_row = actions_row.child(
                    action_button(
                        "connections-action-remove-global",
                        "Remove server definition",
                        false,
                        true,
                        mutating,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.state.connections.begin_confirmation(
                            HubConfirmation::RemoveGlobalServer { key: key.clone() },
                        );
                        cx.notify();
                    })),
                );
            }
            ConnectionAction::Restart => {
                if let (Some(sid), Some(server)) =
                    (active_session.clone(), entry.server_name.clone())
                {
                    actions_row = actions_row.child(
                        icon_action_button(
                            "connections-action-restart",
                            Icon::RotateCcw,
                            "Restart server",
                            mutating,
                            tokens,
                        )
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            app.send(zeal_protocol::ClientCommand::RestartMcpServer {
                                session_id: sid.clone(),
                                server: server.clone(),
                            });
                            app.state.connections.info_note =
                                Some(format!("Restart requested for {server}."));
                            cx.notify();
                        })),
                    );
                }
            }
            ConnectionAction::InspectTrust => {
                actions_row = actions_row.child(
                    action_button(
                        "connections-action-inspect-trust",
                        "Inspect workspace trust",
                        false,
                        false,
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.inspect_workspace_trust_from_hub(cx);
                    })),
                );
            }
        }
    }

    div()
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .min_h_0()
        // Detail header
        .child(
            div()
                .flex_shrink_0()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(ThemeTokens::color(tokens.border_hairline))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    icon_action_button(
                        "connections-detail-back",
                        Icon::ArrowLeft,
                        "Back",
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.connections.back_from_detail();
                        cx.notify();
                    })),
                )
                .child(
                    icon_action_button("connections-detail-close", Icon::X, "Close", false, tokens)
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            app.close_connections_hub(cx);
                        })),
                ),
        )
        .child(content)
        .child(actions_row)
        .into_any_element()
}

fn detail_card(title: &str, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .w_full()
        .p_3()
        .rounded(px(radius::ROW))
        .border_1()
        .border_color(ThemeTokens::color(tokens.border_hairline))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(px(font_size::SECTION_HEADER))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(title.to_string()),
        )
}

fn render_confirmation_overlay(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let Some(confirmation) = app.state.connections.confirmation.clone() else {
        return div().into_any_element();
    };
    let mutating = app.state.connections.mutating;

    let (title, body_lines, confirm_label, is_danger, mutation_key, mutation_action) =
        match &confirmation {
            HubConfirmation::Connect { key } => {
                let entry = app.state.connections.entry(key);
                let name = entry
                    .map(|e| sanitize_single_line(&e.name))
                    .unwrap_or_else(|| sanitize_single_line(&key.id));
                let source = entry.map(|e| source_label(e.source)).unwrap_or("Plugin");
                let scope = entry
                    .map(|e| scope_label(e.scope))
                    .unwrap_or("Global");
                let access = entry.map(access_explanation).unwrap_or(
                    "Enabling writes plugins.<id>.enabled = true to global config.toml. Zeal does not probe credentials while browsing.",
                );
                (
                    format!("Connect {name}?"),
                    vec![
                        format!("Source: {source} · Scope: {scope}"),
                        access.to_string(),
                        "Saves only this plugin's enabled flag in global config.toml.".to_string(),
                    ],
                    "Confirm connect",
                    false,
                    Some(key.clone()),
                    Some(ConnectionMutation::EnablePlugin { id: key.id.clone() }),
                )
            }
            HubConfirmation::DisconnectPlugin { key } => {
                let name = app
                    .state
                    .connections
                    .entry(key)
                    .map(|e| sanitize_single_line(&e.name))
                    .unwrap_or_else(|| sanitize_single_line(&key.id));
                (
                    format!("Disconnect {name}?"),
                    vec![
                        format!("Target: {} (Global plugin)", sanitize_single_line(&key.id)),
                        "Sets enabled = false in global config.toml while keeping the manifest, URL override, credential references, and keychain secrets."
                            .to_string(),
                        "Prevents new turns from using its tools, mentions, or plugin skills. An in-flight turn may finish. Local disconnect does not revoke vendor access."
                            .to_string(),
                    ],
                    "Disconnect",
                    true,
                    Some(key.clone()),
                    Some(ConnectionMutation::DisablePlugin { id: key.id.clone() }),
                )
            }
            HubConfirmation::RemoveGlobalServer { key } => {
                let name = app
                    .state
                    .connections
                    .entry(key)
                    .map(|e| sanitize_single_line(&e.name))
                    .unwrap_or_else(|| sanitize_single_line(&key.id));
                (
                    format!("Remove server definition for {name}?"),
                    vec![
                        format!("Target: {} (Global MCP server)", sanitize_single_line(&key.id)),
                        "Deletes this global server definition from config.toml. Reconnecting later requires re-adding it."
                            .to_string(),
                        "Does not edit project files, shared secrets, or revoke vendor credentials."
                            .to_string(),
                    ],
                    "Remove server definition",
                    true,
                    Some(key.clone()),
                    Some(ConnectionMutation::RemoveGlobalMcp {
                        name: key.id.clone(),
                    }),
                )
            }
            HubConfirmation::DirtySettings { .. } => (
                "Unsaved changes in Raw config.toml".to_string(),
                vec![
                    "Raw config.toml has unsaved changes in Settings. Save or discard them before updating this connection."
                        .to_string(),
                ],
                "Discard unsaved & continue",
                true,
                None,
                None,
            ),
        };

    let is_dirty = matches!(confirmation, HubConfirmation::DirtySettings { .. });
    let dirty_pair = match confirmation {
        HubConfirmation::DirtySettings { key, action } => Some((key, action)),
        _ => None,
    };

    let mut body = div().flex().flex_col().gap_2();
    for line in body_lines {
        body = body.child(
            div()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(line),
        );
    }

    let mut buttons = div()
        .pt_2()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_2()
        .child(
            action_button(
                "connections-confirm-cancel",
                "Cancel",
                false,
                false,
                false,
                tokens,
            )
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.connections.confirmation = None;
                app.state.connections.focus = if app.state.connections.detail_open {
                    HubFocus::Detail
                } else {
                    HubFocus::List
                };
                cx.notify();
            })),
        );

    if let Some((dirty_key, dirty_action)) = dirty_pair {
        buttons = buttons
            .child(
                action_button(
                    "connections-confirm-raw-editor",
                    "Go to Raw config.toml",
                    false,
                    false,
                    false,
                    tokens,
                )
                .on_click(cx.listener(|app, _ev, _w, cx| {
                    app.go_to_raw_config_from_hub(cx);
                })),
            )
            .child(
                action_button(
                    "connections-confirm-discard",
                    confirm_label,
                    false,
                    true,
                    mutating,
                    tokens,
                )
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.discard_settings_and_run_connection_mutation(
                        dirty_key.clone(),
                        dirty_action.clone(),
                        cx,
                    );
                })),
            );
    } else if let (Some(key), Some(action)) = (mutation_key, mutation_action) {
        buttons = buttons.child(
            action_button(
                "connections-confirm-ok",
                confirm_label,
                !is_danger,
                is_danger,
                mutating,
                tokens,
            )
            .on_click(cx.listener(move |app, _ev, _w, cx| {
                app.submit_connection_mutation(key.clone(), action.clone(), cx);
            })),
        );
    }

    div()
        .id("connections-confirm-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .p_4()
        .bg(ThemeTokens::color(tokens.modal_backdrop))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|app, _ev, _w, cx| {
                cx.stop_propagation();
                app.state.connections.confirmation = None;
                app.state.connections.focus = if app.state.connections.detail_open {
                    HubFocus::Detail
                } else {
                    HubFocus::List
                };
                cx.notify();
            }),
        )
        .child(
            div()
                .id("connections-confirm-dialog")
                .w_full()
                .max_w(px(if is_dirty { 460.0 } else { 440.0 }))
                .p_4()
                .rounded(px(radius::MODAL))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .bg(ThemeTokens::color(tokens.surface_raised))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_3()
                .on_mouse_down(MouseButton::Left, |_ev, _w, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(lucide_icon(
                            if is_danger {
                                Icon::TriangleExclamationPoint
                            } else {
                                Icon::Puzzle
                            },
                            16.0,
                            if is_danger {
                                tokens.danger
                            } else {
                                tokens.accent_text
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ThemeTokens::color(tokens.text_primary))
                                .child(title),
                        ),
                )
                .child(body)
                .child(buttons),
        )
        .into_any_element()
}
