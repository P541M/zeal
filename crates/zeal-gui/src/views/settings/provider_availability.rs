//! "Available for new chats": one switch for each provider.

use super::{group_label, grouped_card, setting_row, toggle_switch};
use crate::actions::sanitize_single_line;
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{ClickEvent, Context, IntoElement, ParentElement, Styled, div, prelude::*, px};
use zeal_core::provider_rows;

pub(super) fn render(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let settings = &app.state.settings;
    let locked = settings.saving_config || settings.config_problem.is_some();
    let rows = provider_rows(
        &app.state.available_backends,
        &settings.provider_keys,
        &settings.parsed_config,
        &app.state.setup.provider_health,
    );
    let mut card = grouped_card(tokens);
    for (idx, row) in rows.into_iter().enumerate() {
        let detail = format!("{} · {}", row.ready_text, row.account_text);
        let id = row.id.clone();
        // The ring has to show against both the accent and the off track.
        let ring = ThemeTokens::color(tokens.text_primary);
        let control = toggle_switch(("provider-switch", idx), row.enabled, tokens)
            .p(px(1.0))
            .border_1()
            .border_color(gpui::transparent_black())
            .tab_index(0)
            .focus(move |style| style.border_color(ring))
            .when(locked, |el| el.opacity(0.5).cursor_default())
            .when(!locked, |el| {
                el.on_click(cx.listener(move |app, ev: &ClickEvent, _w, cx| {
                    let pressed_here = std::mem::take(&mut app.button_key_down);
                    if matches!(ev, ClickEvent::Keyboard(_)) && !pressed_here {
                        return;
                    }
                    if let Some(command) = app.state.toggle_provider(&id) {
                        app.send(command);
                    }
                    cx.notify();
                }))
            });
        card = card.child(setting_row(
            app,
            sanitize_single_line(&row.id.label()),
            Some(&detail),
            control,
            tokens,
        ));
    }
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(group_label("Available for new chats", tokens))
        .child(card)
}
