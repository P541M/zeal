//! The Browser tab: URL bar, live picture of the page, its console and network lists, and
//! taking control of the page.

use crate::actions::{InputFocus, KeyTarget};
use crate::browser_model::{BrowserSubTab, MAX_PASTE_CHARS, from_page_point, to_page_point};
use crate::icons::{Icon, lucide_icon};
use crate::theme::{ThemeTokens, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Bounds, Context, Corners, Edges, Image, ImageFormat, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, Point,
    RenderImage, ScrollWheelEvent, Styled, Window, canvas, div, img, point, prelude::*, px, quad,
    size,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeal_protocol::{BrowserInput, BrowserLogEntry, BrowserMouseKind, BrowserPhase};

/// Shortest time between two pointer moves, and between two wheel steps, sent to a page.
const POINTER_INTERVAL: Duration = Duration::from_millis(40);
/// Pixels of a page that one line of a mouse wheel scrolls.
const WHEEL_LINE_PX: f32 = 40.0;
/// Size of the ring around the point that the agent clicked last.
const CLICK_MARK_PX: f32 = 18.0;

/// What the view keeps about the picture on screen and the pointer over it.
#[derive(Default)]
pub(crate) struct BrowserSurface {
    /// The decoded picture that is on screen.
    picture: Option<Arc<RenderImage>>,
    /// The frame that was decoded last, also if that failed.
    source: Option<Arc<Vec<u8>>>,
    session: Option<String>,
    /// Where the page was painted.
    bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Page point of a pressed button.
    pressed: Option<(i32, i32)>,
    last_move: Option<(Instant, (i32, i32))>,
    last_wheel: Option<Instant>,
    /// Wheel distance that was not sent yet.
    wheel: f32,
}

impl ZealGuiApp {
    /// Watches the page while the Browser tab is visible, and stops when it is not.
    pub(crate) fn sync_browser_watch(&mut self) {
        let commands = self.state.sync_browser_watch();
        if !self.send_commands(commands) {
            // Asked again with the next change.
            self.state.forget_browser();
        }
    }

    /// Stops watching before the window closes.
    pub(crate) fn close_browser_watch(&mut self) {
        let commands = self.state.close_browser_watch();
        self.send_commands(commands);
    }

    /// Decodes the newest frame while it is visible. The picture that it replaces leaves
    /// the image cache of the window, or memory would grow with every frame.
    pub(crate) fn sync_browser_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self
            .state
            .right_pane
            .browser
            .frame
            .as_ref()
            .map(|frame| Arc::clone(&frame.jpeg));
        let surface = &mut self.browser_surface;
        let mut old = None;
        if source.is_none() || surface.session != self.state.active_session_id {
            old = surface.picture.take();
            surface.source = None;
            surface.session.clone_from(&self.state.active_session_id);
        }
        let decoded = surface
            .source
            .as_ref()
            .zip(source.as_ref())
            .is_some_and(|(own, new)| Arc::ptr_eq(own, new));
        if let Some(source) = source
            && !decoded
            && self.state.visible_browser_session().is_some()
        {
            let image = Image::from_bytes(ImageFormat::Jpeg, source.to_vec());
            match image.to_image_data(cx.svg_renderer()) {
                Ok(picture) => old = surface.picture.replace(picture).or(old),
                // The last picture stays.
                Err(err) => tracing::debug!(error = %err, "could not decode a browser frame"),
            }
            surface.source = Some(source);
        }
        if let Some(old) = old {
            cx.drop_image(old, Some(window));
        }
    }

    /// Keys while the user has control of the page.
    pub(crate) fn handle_page_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        // `AltGr` arrives as Ctrl and Alt together with the character it types.
        let alt_gr = ks.modifiers.control && ks.modifiers.alt && ks.key_char.is_some();
        let primary = (ks.modifiers.control || ks.modifiers.platform) && !alt_gr;
        let command = if primary && key.eq_ignore_ascii_case("v") {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .and_then(|text| {
                    let text: String = text.chars().take(MAX_PASTE_CHARS).collect();
                    self.state
                        .browser_input(BrowserInput::Text { text: text.into() })
                })
        } else {
            self.state.browser_key(
                key,
                ks.key_char.as_deref(),
                primary,
                ks.modifiers.shift,
                event.is_held,
                Instant::now(),
            )
        };
        if let Some(command) = command {
            self.send(command);
        }
        cx.notify();
    }

    /// Keys in the URL bar.
    pub(crate) fn handle_address_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let key = ks.key.as_str();
        let primary = (ks.modifiers.control || ks.modifiers.platform) && !ks.modifiers.alt;
        let browser = &mut self.state.right_pane.browser;
        match key {
            "enter" => {
                if let Some(command) = self.state.navigate_command() {
                    self.send(command);
                }
            }
            "escape" => {
                browser.address_reset();
                self.state.input_focus = InputFocus::Composer;
            }
            "backspace" => browser.address_backspace(),
            "a" if primary => browser.address_reset(),
            "v" if primary => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    browser.address_type(text.trim());
                }
            }
            _ => {
                if let Some(text) = ks.key_char.as_deref()
                    && !primary
                {
                    browser.address_type(text);
                }
            }
        }
        cx.notify();
    }

    fn page_point(&self, position: Point<Pixels>) -> Option<(i32, i32)> {
        let frame = self.state.right_pane.browser.frame.as_ref()?;
        let bounds = (*self.browser_surface.bounds.borrow())?;
        to_page_point(
            (
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
            ),
            (frame.width, frame.height),
            (f32::from(position.x), f32::from(position.y)),
        )
    }

    fn send_page_input(&mut self, input: BrowserInput) {
        if let Some(command) = self.state.browser_input(input) {
            self.send(command);
        }
    }

    fn send_mouse(&mut self, kind: BrowserMouseKind, (x, y): (i32, i32), click_count: usize) {
        self.send_page_input(BrowserInput::Mouse {
            kind,
            x,
            y,
            click_count: u8::try_from(click_count.min(3)).unwrap_or(1),
        });
    }

    fn page_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if !self.state.right_pane.browser.taken_over {
            return;
        }
        self.state.input_focus = InputFocus::BrowserPage;
        if let Some(point) = self.page_point(event.position) {
            self.browser_surface.pressed = Some(point);
            self.send_mouse(BrowserMouseKind::Down, point, event.click_count);
        }
        cx.notify();
    }

    fn page_mouse_up(&mut self, event: &MouseUpEvent) {
        // A release outside of the page ends where the button was pressed.
        if let Some(pressed) = self.browser_surface.pressed.take() {
            let point = self.page_point(event.position).unwrap_or(pressed);
            self.send_mouse(BrowserMouseKind::Up, point, event.click_count);
        }
    }

    fn page_mouse_move(&mut self, event: &MouseMoveEvent) {
        if !self.state.right_pane.browser.taken_over {
            return;
        }
        let Some(point) = self.page_point(event.position) else {
            return;
        };
        let now = Instant::now();
        let due = self.browser_surface.last_move.is_none_or(|(at, last)| {
            last != point && now.saturating_duration_since(at) >= POINTER_INTERVAL
        });
        if due {
            self.browser_surface.last_move = Some((now, point));
            self.send_mouse(BrowserMouseKind::Move, point, 0);
        }
    }

    fn page_wheel(&mut self, event: &ScrollWheelEvent) {
        if !self.state.right_pane.browser.taken_over {
            return;
        }
        let Some((x, y)) = self.page_point(event.position) else {
            return;
        };
        // A page scrolls down for a positive distance, the window for a negative one.
        self.browser_surface.wheel -= f32::from(event.delta.pixel_delta(px(WHEEL_LINE_PX)).y);
        let now = Instant::now();
        let due = self
            .browser_surface
            .last_wheel
            .is_none_or(|at| now.saturating_duration_since(at) >= POINTER_INTERVAL);
        let dy = self.browser_surface.wheel as i32;
        if due && dy != 0 {
            self.browser_surface.last_wheel = Some(now);
            self.browser_surface.wheel = 0.0;
            self.send_page_input(BrowserInput::Wheel { x, y, dy });
        }
    }
}

/// A small text button.
fn pill(
    id: &'static str,
    label: String,
    selected: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .px_2()
        .py_0p5()
        .rounded(px(radius::TRIGGER))
        .text_xs()
        .bg(ThemeTokens::color(if selected {
            tokens.accent_soft
        } else {
            tokens.bg_pill
        }))
        .text_color(ThemeTokens::color(if selected {
            tokens.accent_text
        } else {
            tokens.text_secondary
        }))
        .child(label)
}

fn nav_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    input: BrowserInput,
    enabled: bool,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .p_1()
        .rounded(px(radius::TRIGGER))
        .tooltip(text_tooltip(label, tokens))
        .child(lucide_icon(
            icon,
            13.0,
            if enabled {
                tokens.text_primary
            } else {
                tokens.text_muted
            },
        ))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|s| s.bg(ThemeTokens::color(tokens.bg_surface_elevated)))
                .on_click(cx.listener(move |app, _ev, _w, _cx| {
                    app.send_page_input(input.clone());
                }))
        })
}

fn url_bar(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let focused = app.state.key_target() == KeyTarget::BrowserAddress;
    let text = app.state.right_pane.browser.address_text().to_string();
    let empty = text.is_empty();
    div()
        .id("browser-url")
        .cursor_text()
        .flex_1()
        .min_w_0()
        .px_2()
        .py_0p5()
        .rounded(px(radius::TRIGGER))
        .bg(ThemeTokens::color(tokens.bg_surface_elevated))
        .border_1()
        .border_color(ThemeTokens::color(if focused {
            tokens.accent
        } else {
            tokens.border_hairline
        }))
        .flex()
        .items_center()
        .overflow_hidden()
        .text_xs()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(ThemeTokens::color(if empty {
                    tokens.text_muted
                } else {
                    tokens.text_primary
                }))
                .child(if empty && !focused {
                    "Enter an address".to_string()
                } else {
                    text
                }),
        )
        .when(focused, |bar| {
            bar.child(caret_bar(app.caret_visible, 13.0, tokens))
        })
        .on_click(cx.listener(|app, _ev, _w, cx| {
            if app.state.key_target() != KeyTarget::BrowserAddress {
                app.state.focus_address();
                cx.notify();
            }
        }))
}

pub(crate) fn render_browser_tab(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let view = &app.state.right_pane.browser;
    let taken_over = view.taken_over;
    let has_page = matches!(view.phase, BrowserPhase::Ready | BrowserPhase::Loading);
    let sub_tab = view.sub_tab;

    let mut toolbar = div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1p5()
        .child(nav_button(
            "browser-back",
            Icon::ArrowLeft,
            "Back",
            BrowserInput::Back,
            taken_over,
            tokens,
            cx,
        ))
        .child(nav_button(
            "browser-forward",
            Icon::ArrowRight,
            "Forward",
            BrowserInput::Forward,
            taken_over,
            tokens,
            cx,
        ))
        .child(nav_button(
            "browser-reload",
            Icon::RotateCcw,
            "Reload",
            BrowserInput::Reload,
            taken_over,
            tokens,
            cx,
        ))
        .child(url_bar(app, tokens, cx));
    if taken_over || has_page {
        let label = if taken_over {
            "Give back"
        } else {
            "Take control"
        };
        toolbar = toolbar.child(
            pill("browser-control", label.to_string(), taken_over, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    if let Some(command) = app.state.take_control_command(!taken_over) {
                        app.send(command);
                        cx.notify();
                    }
                },
            )),
        );
    }

    let mut tabs = div().flex().items_center().gap_1().px_2().pb_1();
    for (id, label, tab) in [
        ("browser-tab-page", "Page".to_string(), BrowserSubTab::Page),
        (
            "browser-tab-console",
            format!("Console ({})", view.console.len()),
            BrowserSubTab::Console,
        ),
        (
            "browser-tab-network",
            format!("Network ({})", view.requests.len()),
            BrowserSubTab::Network,
        ),
    ] {
        tabs = tabs.child(
            pill(id, label, sub_tab == tab, tokens).on_click(cx.listener(
                move |app, _ev, _w, cx| {
                    app.state.right_pane.browser.sub_tab = tab;
                    cx.notify();
                },
            )),
        );
    }
    tabs = tabs.child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_muted))
            .child(view.title.clone()),
    );

    let mono_family = app.state.appearance.mono_font_family();
    let body = match sub_tab {
        BrowserSubTab::Page => render_page(app, tokens, cx).into_any_element(),
        BrowserSubTab::Console => {
            render_log("browser-console", &view.console, mono_family, tokens).into_any_element()
        }
        BrowserSubTab::Network => {
            render_log("browser-network", &view.requests, mono_family, tokens).into_any_element()
        }
    };

    div()
        .id("browser-tab")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(toolbar)
        .when(taken_over, |tab| {
            tab.child(
                div()
                    .mx_2()
                    .mb_1()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::TRIGGER))
                    .bg(ThemeTokens::color(tokens.accent_soft))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.accent_text))
                    .child("You control the browser. Press Escape twice to give it back."),
            )
        })
        .child(tabs)
        // A message about a page that is shown, such as a refused link.
        .when_some(view.message.clone().filter(|_| has_page), |tab, message| {
            tab.child(
                div()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(message),
            )
        })
        .child(body)
}

fn render_page(
    app: &ZealGuiApp,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    let view = &app.state.right_pane.browser;
    let picture = app
        .browser_surface
        .picture
        .clone()
        .filter(|_| view.frame.is_some());
    let Some(picture) = picture else {
        let message = view.message.clone();
        let text = match view.phase {
            BrowserPhase::Starting => "Starting the browser…".to_string(),
            BrowserPhase::Loading => "Loading…".to_string(),
            BrowserPhase::Ready => "Waiting for the picture of the page…".to_string(),
            BrowserPhase::Failed => message.unwrap_or_else(|| "The browser failed.".to_string()),
            BrowserPhase::Closed if view.no_browser => {
                "No supported browser was found. Install Chrome, Edge, Brave or Chromium, or \
                 set the path of one as `browser.executable` in the settings."
                    .to_string()
            }
            BrowserPhase::Closed => message.unwrap_or_else(|| {
                "No page is open. Enter an address above, or ask the agent to open one.".to_string()
            }),
        };
        return div()
            .flex_1()
            .min_h_0()
            .w_full()
            .p_6()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(ThemeTokens::color(tokens.text_secondary))
            .child(text)
            .into_any_element();
    };

    let bounds = Rc::clone(&app.browser_surface.bounds);
    let click = view
        .frame
        .as_ref()
        .map(|frame| (frame.width, frame.height))
        .zip(view.click)
        .filter(|_| !view.taken_over);
    let accent = ThemeTokens::color(tokens.accent);
    div()
        .id("browser-page")
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(img(picture).size_full().object_fit(ObjectFit::Contain))
        .child(
            canvas(
                move |area, _window, _cx| *bounds.borrow_mut() = Some(area),
                move |area, (), window, _cx| {
                    let pane = (
                        f32::from(area.origin.x),
                        f32::from(area.origin.y),
                        f32::from(area.size.width),
                        f32::from(area.size.height),
                    );
                    if let Some((x, y)) =
                        click.and_then(|(page, click)| from_page_point(pane, page, click))
                    {
                        let half = px(CLICK_MARK_PX / 2.0);
                        window.paint_quad(quad(
                            Bounds::new(
                                point(px(x) - half, px(y) - half),
                                size(px(CLICK_MARK_PX), px(CLICK_MARK_PX)),
                            ),
                            Corners::all(half),
                            gpui::transparent_black(),
                            Edges::all(px(2.0)),
                            accent,
                            gpui::BorderStyle::Solid,
                        ));
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|app, ev, _w, cx| app.page_mouse_down(ev, cx)),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|app, ev, _w, _cx| app.page_mouse_up(ev)),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|app, ev, _w, _cx| app.page_mouse_up(ev)),
        )
        .on_mouse_move(cx.listener(|app, ev, _w, _cx| app.page_mouse_move(ev)))
        .on_scroll_wheel(cx.listener(|app, ev, _w, _cx| app.page_wheel(ev)))
        .into_any_element()
}

fn render_log(
    id: &'static str,
    entries: &std::collections::VecDeque<BrowserLogEntry>,
    mono_family: &'static str,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let mut list = div()
        .id(id)
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .px_2()
        .pb_2()
        .flex()
        .flex_col()
        .gap_1()
        .text_xs()
        .font_family(mono_family);
    if entries.is_empty() {
        return list.child(
            div()
                .text_color(ThemeTokens::color(tokens.text_muted))
                .child("Nothing yet."),
        );
    }
    // The newest entry is at the top, where it is seen without scrolling.
    for entry in entries.iter().rev() {
        let status = entry
            .status
            .map_or_else(String::new, |status| format!(" {status}"));
        list = list.child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_color(ThemeTokens::color(if entry.level == "error" {
                            tokens.danger
                        } else {
                            tokens.text_secondary
                        }))
                        .child(format!("{}{status}  {}", entry.level, entry.text)),
                )
                .when(!entry.url.is_empty(), |row| {
                    row.child(
                        div()
                            .truncate()
                            .text_color(ThemeTokens::color(tokens.text_muted))
                            .child(entry.url.clone()),
                    )
                }),
        );
    }
    list
}
