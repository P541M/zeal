//! "Available for new chats": one switch for each provider.

use super::{group_label, grouped_card, setting_row, toggle_switch};
use crate::actions::sanitize_single_line;
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{Context, IntoElement, ParentElement, Styled, div, prelude::*};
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
        let control = toggle_switch(("provider-switch", idx), row.enabled, tokens)
            .when(locked, |el| el.opacity(0.5).cursor_default())
            .when(!locked, |el| {
                el.on_click(cx.listener(move |app, _ev, _w, cx| {
                    if let Some(command) = app.state.toggle_provider(&id) {
                        app.send(command);
                    }
                    cx.notify();
                }))
            });
        card = card.child(setting_row(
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
