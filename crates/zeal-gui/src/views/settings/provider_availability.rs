//! Reusable availability toggle control for Providers settings.

use super::toggle_switch;
use crate::theme::ThemeTokens;
use crate::views::ZealGuiApp;
use gpui::{ClickEvent, Context, Styled, prelude::*, px};
use zeal_core::ProviderId;

/// Availability switch wired to `app.state.toggle_provider` with its
/// confirmation flow (#208) and keyboard focus ring.
pub(super) fn availability_toggle(
    id: (&'static str, usize),
    enabled: bool,
    locked: bool,
    provider_id: ProviderId,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> gpui::Stateful<gpui::Div> {
    // The ring has to show against both the accent and the off track.
    let ring = ThemeTokens::color(tokens.text_primary);
    toggle_switch(id, enabled, tokens)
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
                if let Some(command) = app.state.toggle_provider(&provider_id) {
                    app.send(command);
                }
                cx.notify();
            }))
        })
}
