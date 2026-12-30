use super::{
    group_label, grouped_card, option_pill, row_divider, section_heading, segment_pill,
    segmented_group, setting_row,
};
use crate::actions::sanitize_single_line;
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{ClipboardItem, Context, IntoElement, ParentElement, Styled, div, prelude::*};
use zeal_core::config::UpdateChannel;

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
    let copy = option_pill(("about-copy", 0), copy_label, false, tokens).on_click(cx.listener(
        |app, _ev, _w, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(app.state.build.summary()));
            app.state.build_copied = true;
            cx.notify();
        },
    ));
    let notes = option_pill(("about-notes", 0), "Open", false, tokens).on_click(cx.listener(
        |app, _ev, _w, cx| {
            let latest = app.state.update_latest.as_deref();
            cx.open_url(&app.state.build.release_notes_url(latest));
        },
    ));

    let mut build_card = grouped_card(tokens).child(setting_row(
        app,
        format!("Zeal {}", build.version),
        Some(&format!("{} · {}", build.channel.label(), build.target)),
        copy,
        tokens,
    ));
    if let Some(metadata) = build.metadata() {
        build_card = build_card.child(row_divider(tokens)).child(setting_row(
            app,
            "Build",
            Some(&metadata),
            div(),
            tokens,
        ));
    }
    if let Some((name, command)) = &build.package_manager {
        build_card = build_card.child(row_divider(tokens)).child(setting_row(
            app,
            format!("Installed with {name}"),
            Some(&format!(
                "Zeal does not replace itself here. Upgrade with `{command}`."
            )),
            div(),
            tokens,
        ));
    }
    build_card = build_card.child(row_divider(tokens)).child(setting_row(
        app,
        "Release notes",
        Some("Opens GitHub in your browser."),
        notes,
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
    let check_label = if checking { "Checking…" } else { "Check now" };
    let check_now = option_pill(("update-check", 0), check_label, false, tokens)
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
        Some("Not connected to Zeal.".to_string())
    } else if checking {
        None
    } else {
        app.state.update_result.as_deref().map(sanitize_single_line)
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading(
            "About & Updates",
            "This build of Zeal and newer releases.",
            tokens,
        ))
        .child(group_label("This build", tokens))
        .child(build_card)
        .child(group_label("Updates", tokens))
        .child(
            grouped_card(tokens)
                .child(setting_row(
                    app,
                    "Check for new versions",
                    Some("Once a day with Stable. Zeal never installs by itself."),
                    channel_row,
                    tokens,
                ))
                .child(row_divider(tokens))
                .child(setting_row(
                    app,
                    app.state.update_title(),
                    detail.as_deref(),
                    check_now,
                    tokens,
                )),
        )
}
