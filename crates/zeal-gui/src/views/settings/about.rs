//! About & Updates settings section: build identity, clipboard version info,
//! manual update check, channel selection, and project links.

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

const RELEASES_URL: &str = "https://github.com/P541M/zeal/releases";
const REPOSITORY_URL: &str = "https://github.com/P541M/zeal";

fn link_row(
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    url: &'static str,
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Stateful<gpui::Div> {
    super::search_row(app, title, tokens)
        .id(id)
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
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(subtitle),
                ),
        )
        .child(lucide_icon(Icon::ChevronRight, 14.0, tokens.text_muted))
        .on_click(cx.listener(move |_app, _ev, _w, cx| {
            cx.open_url(url);
        }))
}

pub(super) fn render_about_section(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let version = env!("CARGO_PKG_VERSION");
    let checking = app.state.update_check_pending;
    let disconnected = app.state.disconnected.is_some();
    let can_check = !checking && !disconnected;
    let check_label = if checking {
        "Checking…"
    } else {
        "Check for updates"
    };

    let status_title = if checking {
        "Checking for updates…".to_string()
    } else if disconnected {
        "Disconnected".to_string()
    } else if let Some(result) = app.state.update_result.as_deref() {
        sanitize_single_line(result)
    } else {
        "Ready to check".to_string()
    };
    let status_desc = if disconnected {
        "Reconnect to check for updates.".to_string()
    } else {
        format!("Current version {version}. Fuller updater metadata is tracked in #206.")
    };

    let check_btn = option_pill(("update-check", 0), check_label, false, tokens)
        .when(!can_check, |btn| btn.opacity(0.5).cursor_default())
        .when(can_check, |btn| {
            btn.on_click(cx.listener(|app, _ev, _w, cx| {
                if let Some(command) = app.state.check_for_update()
                    && !app.send(command)
                {
                    app.state.update_check_pending = false;
                }
                cx.notify();
            }))
        });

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

    let copy_info_btn = option_pill(("about-copy-version", 0), "Copy", false, tokens).on_click(
        cx.listener(|app, _ev, _w, cx| {
            let info = sanitize_single_line(&format!(
                "Zeal {} ({}/{})",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH
            ));
            cx.write_to_clipboard(ClipboardItem::new_string(info));
            app.state.settings.feedback_message =
                Some("Copied version info to clipboard.".to_string());
            app.state.settings.feedback_is_error = false;
            cx.notify();
        }),
    );

    let identity_card = grouped_card(tokens)
        .child(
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
                                        .child("Pure Rust coding workspace"),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(MONO_FONT)
                        .text_size(px(font_size::TRIGGER))
                        .text_color(ThemeTokens::color(tokens.text_secondary))
                        .child(version),
                ),
        )
        .child(row_divider(tokens))
        .child(setting_row(
            app,
            "Version info",
            Some("For a bug report: version, OS, and architecture."),
            copy_info_btn,
            tokens,
        ));

    let updates_card = grouped_card(tokens)
        .child(
            super::search_row(app, "Check for updates", tokens).child(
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
                                    .child(status_title),
                            )
                            .child(
                                div()
                                    .text_size(px(font_size::TRIGGER))
                                    .text_color(ThemeTokens::color(tokens.text_secondary))
                                    .child(status_desc),
                            ),
                    )
                    .child(div().flex_shrink_0().child(check_btn)),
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

    let links_card = grouped_card(tokens)
        .child(link_row(
            "about-releases",
            "Release notes",
            "github.com/P541M/zeal/releases",
            RELEASES_URL,
            app,
            tokens,
            cx,
        ))
        .child(row_divider(tokens))
        .child(link_row(
            "about-repository",
            "Repository",
            "github.com/P541M/zeal",
            REPOSITORY_URL,
            app,
            tokens,
            cx,
        ));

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
        .child(links_card)
}
