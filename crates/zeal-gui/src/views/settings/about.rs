//! About & Updates settings section: real build identity (#206), clipboard
//! summary copy, manual update check, channel selection, and project links.

use super::{
    group_label, grouped_card, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row,
};
use crate::actions::sanitize_single_line;
use crate::icons::{Icon, brand_mark, lucide_icon};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{MONO_FONT, ZealGuiApp};
use gpui::{
    ClipboardItem, Context, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px,
};
use zeal_core::config::UpdateChannel;

const REPOSITORY_URL: &str = "https://github.com/P541M/zeal";

pub(super) fn render_about_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let build = &app.state.build;

    let copy_label = if app.state.build_copied {
        "Copied"
    } else {
        "Copy summary"
    };
    let copy_btn = option_pill(("about-copy", 0), copy_label, false, tokens).on_click(cx.listener(
        |app, _ev, _w, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(app.state.build.summary()));
            app.state.build_copied = true;
            cx.notify();
        },
    ));

    let mut identity_card = grouped_card(tokens).child(
        div()
            .w_full()
            .px(px(11.0))
            .min_h(px(54.0))
            .py(px(if app.state.appearance.density.is_compact() {
                6.0
            } else {
                10.0
            }))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .child(brand_mark(20.0, tokens.text_primary))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(font_size::BASE))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ThemeTokens::color(tokens.text_primary))
                                    .child("Zeal"),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(format!("{} · {}", build.channel.label(), build.target)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(MONO_FONT)
                    .text_size(px(font_size::TRIGGER))
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(build.version.clone()),
            ),
    );

    if let Some(metadata) = build.metadata() {
        identity_card = identity_card.child(row_divider(tokens)).child(setting_row(
            app,
            "Build",
            Some(&metadata),
            div(),
            tokens,
        ));
    }
    if let Some((name, step)) = &build.package_manager {
        identity_card = identity_card.child(row_divider(tokens)).child(setting_row(
            app,
            format!("Installed with {name}"),
            Some(&format!(
                "Zeal does not replace itself here. {step} to upgrade."
            )),
            div(),
            tokens,
        ));
    }
    identity_card = identity_card.child(row_divider(tokens)).child(setting_row(
        app,
        "Version info",
        Some("For a bug report: version, channel, target, and build details."),
        copy_btn,
        tokens,
    ));

    let channel = app.state.settings.parsed_config.updates.channel;
    let mut channel_row = segmented_group(tokens);
    for (idx, (label, value, wanted)) in [
        ("Off", "\"off\"", UpdateChannel::Off),
        ("Stable", "\"stable\"", UpdateChannel::Stable),
    ]
    .into_iter()
    .enumerate()
    {
        channel_row = channel_row.child(
            segment_pill(("update-channel", idx), label, channel == wanted, tokens).on_click(
                cx.listener(move |app, _ev, _w, cx| {
                    app.set_config_value("updates", "channel", value, cx);
                }),
            ),
        );
    }

    let checking = app.state.update_check_pending;
    let disconnected = app.state.disconnected.is_some();
    let can_check = !checking && !disconnected;
    let check_now = option_pill(
        ("update-check", 0),
        if checking { "" } else { "Check now" },
        false,
        tokens,
    )
    .when(checking, |el| {
        el.child(
            super::super::Loading::inline("Checking…", tokens, app.state.appearance.reduced_motion)
                .key("update-check")
                .immediate_label()
                .text_size(font_size::BUTTON)
                .color_secondary(tokens.text_primary),
        )
    })
    .when(!can_check, |el| el.opacity(0.5).cursor_default())
    .when(can_check, |el| {
        el.on_click(cx.listener(|app, _ev, _w, cx| {
            if let Some(command) = app.state.check_for_update()
                && !app.send(command)
            {
                app.state.update_check_pending = false;
            }
            cx.notify();
        }))
    });
    let detail = if disconnected {
        Some("Reconnect to check for updates.".to_string())
    } else if checking {
        None
    } else {
        app.state
            .update_result
            .as_deref()
            .map(|result| app.state.shown(&sanitize_single_line(result)))
    };

    let updates_card = grouped_card(tokens)
        .child(
            super::search_row(app, "Check for updates", tokens).child(
                super::search_row(app, "Check for new versions", tokens).child(
                    div()
                        .w_full()
                        .px(px(11.0))
                        .min_h(px(50.0))
                        .py(px(if app.state.appearance.density.is_compact() {
                            6.0
                        } else {
                            10.0
                        }))
                        .rounded(px(radius::ROW))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_x_3()
                        .gap_y_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(174.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(font_size::BASE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ThemeTokens::color(tokens.text_primary))
                                        .child(app.state.update_title()),
                                )
                                .when_some(detail, |el, desc| {
                                    el.child(
                                        div()
                                            .text_size(px(font_size::TRIGGER))
                                            .text_color(ThemeTokens::color(tokens.text_secondary))
                                            .child(desc),
                                    )
                                }),
                        )
                        .child(div().flex_shrink_0().child(check_now)),
                ),
            ),
        )
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Update channel",
            Some("Choose whether Zeal checks Stable releases once a day."),
            channel_row,
            tokens,
        ));

    let notes_row = super::search_row(app, "Release notes", tokens)
        .id("about-notes")
        .tab_index(0)
        .focus(super::super::provider_login::focus_style(tokens))
        .cursor_pointer()
        .w_full()
        .px(px(11.0))
        .min_h(px(50.0))
        .py(px(if app.state.appearance.density.is_compact() {
            6.0
        } else {
            10.0
        }))
        .rounded(px(radius::ROW))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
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
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Release notes"),
                )
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Opens GitHub in your browser."),
                ),
        )
        .child(lucide_icon(Icon::ChevronRight, 14.0, tokens.text_muted))
        .on_click(cx.listener(|app, _ev, _w, cx| {
            let latest = app.state.update_latest.as_deref();
            cx.open_url(&app.state.build.release_notes_url(latest));
        }));

    let repo_row = super::search_row(app, "Repository", tokens)
        .id("about-repository")
        .tab_index(0)
        .focus(super::super::provider_login::focus_style(tokens))
        .cursor_pointer()
        .w_full()
        .px(px(11.0))
        .min_h(px(50.0))
        .py(px(if app.state.appearance.density.is_compact() {
            6.0
        } else {
            10.0
        }))
        .rounded(px(radius::ROW))
        .hover(|s| s.bg(ThemeTokens::color(tokens.surface_row_hover)))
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
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(font_size::BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ThemeTokens::color(tokens.text_primary))
                        .child("Repository"),
                )
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("github.com/P541M/zeal"),
                ),
        )
        .child(lucide_icon(Icon::ChevronRight, 14.0, tokens.text_muted))
        .on_click(cx.listener(|_app, _ev, _w, cx| {
            cx.open_url(REPOSITORY_URL);
        }));

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_heading(
            "About & Updates",
            "Which Zeal this is, and keeping it up to date.",
            tokens,
        ))
        .child(div().pt_2().child(identity_card))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(group_label("Updates", tokens))
                .child(
                    div()
                        .px(px(16.0))
                        .pb_1()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child("Checks once a day on Stable. Zeal never installs updates automatically."),
                ),
        )
        .child(updates_card)
        .child(group_label("Links", tokens))
        .child(grouped_card(tokens).child(notes_row).child(row_divider(tokens)).child(repo_row))
}
