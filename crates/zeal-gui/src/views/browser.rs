//! The Browser tab: URL bar, live picture of the page, its console and network lists, and
//! taking control of the page.

use crate::actions::{InputFocus, KeyTarget};
use crate::browser_model::{
    BrowserDisplayState, BrowserSubTab, MAX_PASTE_CHARS, from_page_point, pane_size, to_page_point,
};
use crate::icons::{Icon, lucide_icon};
use crate::theme::{ThemeTokens, font_size, radius};
use crate::views::{ZealGuiApp, caret_bar, text_tooltip};
use gpui::{
    Bounds, Context, Corners, Edges, Image, ImageFormat, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, Point,
    RenderImage, ScrollWheelEvent, Styled, Task, Window, canvas, div, img, point, prelude::*, px,
    quad, size,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeal_protocol::{BrowserInput, BrowserLogEntry, BrowserMouseKind, BrowserPhase};

/// Shortest time between two pointer moves, and between two wheel steps, sent to a page.
const POINTER_INTERVAL: Duration = Duration::from_millis(40);
/// Wait before a measured pane size is sent to the daemon.
const RESIZE_SETTLE: Duration = Duration::from_millis(150);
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
    /// Last measured logical size and display scale percent of the page area.
    measured: Option<(u32, u32, u16)>,
    /// Debounce timer for sending `measured` to the daemon.
    settle: Option<Task<()>>,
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

    /// Schedules a resize once the measured Browser page area stays unchanged.
    pub(crate) fn resize_browser_page(&mut self, pane: (u32, u32, u16), cx: &mut Context<Self>) {
        if self.state.visible_browser_session().is_none()
            || self.browser_surface.measured == Some(pane)
        {
            return;
        }
        self.browser_surface.measured = Some(pane);
        self.browser_surface.settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RESIZE_SETTLE).await;
            let _ = this.update(cx, |app, cx| {
                app.state.browser_pane = Some(pane);
                cx.notify();
            });
        }));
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

    fn frame_size(&self) -> (u32, u32) {
        self.state
            .right_pane
            .browser
            .frame
            .as_ref()
            .map_or((0, 0), |frame| (frame.width, frame.height))
    }

    fn send_page_input(&mut self, input: BrowserInput) {
        if let Some(command) = self.state.browser_input(input) {
            self.send(command);
        }
    }

    fn send_mouse(&mut self, kind: BrowserMouseKind, (x, y): (i32, i32), click_count: usize) {
        let page = self.frame_size();
        self.send_page_input(BrowserInput::Mouse {
            kind,
            x,
            y,
            click_count: u8::try_from(click_count.min(3)).unwrap_or(1),
            page,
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
            let page = self.frame_size();
            self.send_page_input(BrowserInput::Wheel { x, y, dy, page });
        }
    }
}

/// A compact icon button with visual-center alignment and tooltip.
fn tool_icon_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    selected: bool,
    enabled: bool,
    count: Option<usize>,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let icon_color = if !enabled {
        tokens.text_muted
    } else if selected {
        tokens.accent_text
    } else {
        tokens.text_secondary
    };
    div()
        .id(id)
        .flex_shrink_0()
        .h(px(26.0))
        .min_w(px(26.0))
        .px_1p5()
        .rounded(px(radius::CONTROL))
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .when(selected, |b| b.bg(ThemeTokens::color(tokens.accent_soft)))
        .when(enabled, |b| {
            b.cursor_pointer().hover(|s| {
                s.bg(ThemeTokens::color(if selected {
                    tokens.accent_soft
                } else {
                    tokens.surface_subtle
                }))
            })
        })
        .tooltip(text_tooltip(label, tokens))
        .child(lucide_icon(icon, 13.0, icon_color))
        .when_some(count.filter(|n| *n > 0), |b, n| {
            b.child(
                div()
                    .text_size(px(font_size::MICRO))
                    .text_color(ThemeTokens::color(if selected {
                        tokens.accent_text
                    } else {
                        tokens.text_muted
                    }))
                    .child(if n > 99 {
                        "99+".to_string()
                    } else {
                        n.to_string()
                    }),
            )
        })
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
    tool_icon_button(id, icon, label, false, enabled, None, tokens).when(enabled, |button| {
        button.on_click(cx.listener(move |app, _ev, _w, _cx| {
            app.send_page_input(input.clone());
        }))
    })
}

fn overflow_menu_row(
    id: &'static str,
    icon: Icon,
    label: String,
    active: bool,
    tokens: &ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px_2p5()
        .py_1p5()
        .rounded(px(radius::ROW))
        .flex()
        .items_center()
        .gap_2()
        .text_xs()
        .when(active, |row| row.bg(ThemeTokens::color(tokens.accent_soft)))
        .text_color(ThemeTokens::color(if active {
            tokens.accent_text
        } else {
            tokens.text_primary
        }))
        .hover(|s| {
            s.bg(ThemeTokens::color(if active {
                tokens.accent_soft
            } else {
                tokens.surface_row_hover
            }))
        })
        .child(lucide_icon(
            icon,
            13.0,
            if active {
                tokens.accent_text
            } else {
                tokens.text_secondary
            },
        ))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .when(active, |row| {
            row.child(lucide_icon(Icon::Check, 12.0, tokens.accent_text))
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
        .h(px(28.0))
        .px_2p5()
        .rounded_full()
        .bg(ThemeTokens::color(tokens.surface_input_subtle))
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
                    "Search or enter address…".to_string()
                } else {
                    text
                }),
        )
        .when(focused, |bar| {
            bar.child(caret_bar(app.caret_visible, 13.0, tokens))
        })
        .on_click(cx.listener(|app, _ev, _w, cx| {
            app.state.right_pane.browser.overflow_open = false;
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
    let display = view.display_state();
    let can_reload = taken_over
        || has_page
        || matches!(
            display,
            BrowserDisplayState::Blocked
                | BrowserDisplayState::Offline
                | BrowserDisplayState::Failed
        );
    let sub_tab = view.sub_tab;
    let overflow_open = view.overflow_open;
    let console_count = view.console.len();
    let network_count = view.requests.len();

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
        .child(
            tool_icon_button(
                "browser-reload",
                Icon::RotateCcw,
                "Reload",
                false,
                can_reload,
                None,
                tokens,
            )
            .when(can_reload, |button| {
                button.on_click(cx.listener(move |app, _ev, _w, cx| {
                    if let Some(command) = app.state.reload_browser_command() {
                        app.send(command);
                    }
                    cx.notify();
                }))
            }),
        )
        .child(url_bar(app, tokens, cx));

    if taken_over || has_page {
        let label = if taken_over {
            "Give back"
        } else {
            "Take control"
        };
        let tip = if taken_over {
            "Give control back to the agent"
        } else {
            "Take control of this page"
        };
        toolbar = toolbar.child(
            div()
                .id("browser-control")
                .cursor_pointer()
                .flex_shrink_0()
                .h(px(26.0))
                .px_2p5()
                .rounded_full()
                .flex()
                .items_center()
                .text_xs()
                .bg(ThemeTokens::color(if taken_over {
                    tokens.accent_soft
                } else {
                    tokens.surface_button_secondary
                }))
                .text_color(ThemeTokens::color(if taken_over {
                    tokens.accent_text
                } else {
                    tokens.text_primary
                }))
                .hover(|s| {
                    s.bg(ThemeTokens::color(if taken_over {
                        tokens.accent_soft
                    } else {
                        tokens.surface_button_secondary_hover
                    }))
                })
                .tooltip(text_tooltip(tip, tokens))
                .child(label)
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.state.right_pane.browser.overflow_open = false;
                    if let Some(command) = app.state.take_control_command(!taken_over) {
                        app.send(command);
                        cx.notify();
                    }
                })),
        );
    }

    toolbar = toolbar
        .child(
            tool_icon_button(
                "browser-tab-console",
                Icon::SquareTerminal,
                "Console",
                sub_tab == BrowserSubTab::Console,
                true,
                Some(console_count),
                tokens,
            )
            .on_click(cx.listener(|app, _ev, _w, cx| {
                let browser = &mut app.state.right_pane.browser;
                browser.overflow_open = false;
                browser.sub_tab = if browser.sub_tab == BrowserSubTab::Console {
                    BrowserSubTab::Page
                } else {
                    BrowserSubTab::Console
                };
                cx.notify();
            })),
        )
        .child(
            tool_icon_button(
                "browser-tab-network",
                Icon::Activity,
                "Network",
                sub_tab == BrowserSubTab::Network,
                true,
                Some(network_count),
                tokens,
            )
            .on_click(cx.listener(|app, _ev, _w, cx| {
                let browser = &mut app.state.right_pane.browser;
                browser.overflow_open = false;
                browser.sub_tab = if browser.sub_tab == BrowserSubTab::Network {
                    BrowserSubTab::Page
                } else {
                    BrowserSubTab::Network
                };
                cx.notify();
            })),
        )
        .child(
            tool_icon_button(
                "browser-overflow",
                Icon::Ellipsis,
                "More browser actions",
                overflow_open,
                true,
                None,
                tokens,
            )
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.state.right_pane.browser.overflow_open =
                    !app.state.right_pane.browser.overflow_open;
                cx.notify();
            })),
        );

    let mono_family = app.state.appearance.mono_font_family();
    let body = match sub_tab {
        BrowserSubTab::Page => {
            let entity = cx.entity();
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .child(
                    canvas(
                        move |area, window, cx| {
                            let Some(pane) = pane_size(
                                f32::from(area.size.width),
                                f32::from(area.size.height),
                                window.scale_factor(),
                            ) else {
                                return;
                            };
                            let needs = {
                                let app = entity.read(cx);
                                app.state.visible_browser_session().is_some()
                                    && app.browser_surface.measured != Some(pane)
                            };
                            if needs {
                                let entity = entity.clone();
                                cx.defer(move |cx| {
                                    entity.update(cx, |app, cx| {
                                        app.resize_browser_page(pane, cx);
                                    });
                                });
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
                .child(render_page(app, tokens, cx))
                .into_any_element()
        }
        BrowserSubTab::Console => {
            render_log("browser-console", &view.console, mono_family, tokens).into_any_element()
        }
        BrowserSubTab::Network => {
            render_log("browser-network", &view.requests, mono_family, tokens).into_any_element()
        }
    };

    div()
        .id("browser-tab")
        .relative()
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
                    .px_2p5()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.accent_soft))
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.accent_text))
                    .child("You control the browser. Press Escape twice to give it back."),
            )
        })
        // A message about a page that is shown, such as a refused link.
        .when_some(view.message.clone().filter(|_| has_page), |tab, message| {
            tab.child(
                div()
                    .mx_2()
                    .mb_1()
                    .px_2()
                    .py_1()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_subtle))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_secondary))
                    .child(lucide_icon(
                        Icon::ShieldExclamationPoint,
                        12.0,
                        tokens.warning,
                    ))
                    .child(div().min_w_0().truncate().child(message)),
            )
        })
        .child(body)
        .when(overflow_open, |tab| {
            let mut menu = div()
                .id("browser-overflow-menu")
                .absolute()
                .top(px(38.0))
                .right(px(8.0))
                .w(px(196.0))
                .p_1()
                .rounded(px(radius::POPOVER))
                .bg(ThemeTokens::color(tokens.surface_raised))
                .border_1()
                .border_color(ThemeTokens::color(tokens.border_subtle))
                .shadow_md()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    overflow_menu_row(
                        "browser-menu-page",
                        Icon::FileText,
                        "Page".to_string(),
                        sub_tab == BrowserSubTab::Page,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.right_pane.browser.sub_tab = BrowserSubTab::Page;
                        app.state.right_pane.browser.overflow_open = false;
                        cx.notify();
                    })),
                )
                .child(
                    overflow_menu_row(
                        "browser-menu-console",
                        Icon::SquareTerminal,
                        format!("Console ({console_count})"),
                        sub_tab == BrowserSubTab::Console,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.right_pane.browser.sub_tab = BrowserSubTab::Console;
                        app.state.right_pane.browser.overflow_open = false;
                        cx.notify();
                    })),
                )
                .child(
                    overflow_menu_row(
                        "browser-menu-network",
                        Icon::Activity,
                        format!("Network ({network_count})"),
                        sub_tab == BrowserSubTab::Network,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.state.right_pane.browser.sub_tab = BrowserSubTab::Network;
                        app.state.right_pane.browser.overflow_open = false;
                        cx.notify();
                    })),
                )
                .child(
                    div()
                        .my_0p5()
                        .h(px(1.0))
                        .w_full()
                        .bg(ThemeTokens::color(tokens.border_hairline)),
                )
                .child(
                    overflow_menu_row(
                        "browser-menu-home",
                        Icon::Globe,
                        "Home".to_string(),
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if let Some(command) = app.state.navigate_home_command() {
                            app.send(command);
                        }
                        cx.notify();
                    })),
                )
                .child(
                    overflow_menu_row(
                        "browser-menu-reload",
                        Icon::RotateCcw,
                        "Reload".to_string(),
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        if let Some(command) = app.state.reload_browser_command() {
                            app.send(command);
                        }
                        cx.notify();
                    })),
                );
            if taken_over || has_page {
                let control_label = if taken_over {
                    "Give back control"
                } else {
                    "Take control"
                };
                menu = menu.child(
                    overflow_menu_row(
                        "browser-menu-control",
                        Icon::Shield,
                        control_label.to_string(),
                        false,
                        tokens,
                    )
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        app.state.right_pane.browser.overflow_open = false;
                        if let Some(command) = app.state.take_control_command(!taken_over) {
                            app.send(command);
                        }
                        cx.notify();
                    })),
                );
            }
            tab.child(menu)
        })
}

fn state_panel(
    icon: Icon,
    icon_color: u32,
    heading: &'static str,
    detail: String,
    action: Option<(&'static str, &'static str, bool)>,
    tokens: &ThemeTokens,
    cx: &mut Context<ZealGuiApp>,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .p_6()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2p5()
        .child(
            div()
                .w(px(36.0))
                .h(px(36.0))
                .rounded_full()
                .bg(ThemeTokens::color(tokens.surface_subtle))
                .flex()
                .items_center()
                .justify_center()
                .child(lucide_icon(icon, 16.0, icon_color)),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(ThemeTokens::color(tokens.text_primary))
                .child(heading),
        )
        .child(
            div()
                .max_w(px(340.0))
                .text_center()
                .text_xs()
                .text_color(ThemeTokens::color(tokens.text_secondary))
                .child(detail),
        )
        .when_some(action, |panel, (id, label, go_home)| {
            panel.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .mt_1()
                    .h(px(28.0))
                    .px_3()
                    .rounded(px(radius::CONTROL))
                    .bg(ThemeTokens::color(tokens.surface_button_secondary))
                    .hover(|s| s.bg(ThemeTokens::color(tokens.surface_button_secondary_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(ThemeTokens::color(tokens.text_primary))
                    .child(label)
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        let cmd = if go_home {
                            app.state.navigate_home_command()
                        } else {
                            app.state.retry_browser_command()
                        };
                        if let Some(command) = cmd {
                            app.send(command);
                        }
                        cx.notify();
                    })),
            )
        })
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
        return match view.display_state() {
            BrowserDisplayState::Loading | BrowserDisplayState::Page => {
                let heading = match view.phase {
                    BrowserPhase::Starting => "Starting browser…",
                    BrowserPhase::Loading => "Loading page…",
                    _ => "Waiting for page preview…",
                };
                let detail = if !view.url.is_empty() {
                    view.url.clone()
                } else {
                    "Preparing the isolated browser session.".to_string()
                };
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_6()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2p5()
                    .child(super::Loading::new(
                        heading,
                        32.0,
                        tokens,
                        app.state.appearance.reduced_motion,
                    ))
                    .child(
                        div()
                            .max_w(px(340.0))
                            .text_center()
                            .text_xs()
                            .text_color(ThemeTokens::color(tokens.text_secondary))
                            .child(detail),
                    )
                    .into_any_element()
            }
            BrowserDisplayState::Blocked => state_panel(
                Icon::ShieldExclamationPoint,
                tokens.warning,
                "Page blocked",
                message.unwrap_or_else(|| "This address is blocked by browser policy.".to_string()),
                Some(("browser-retry", "Retry", false)),
                tokens,
                cx,
            )
            .into_any_element(),
            BrowserDisplayState::Offline => state_panel(
                Icon::TriangleExclamationPoint,
                tokens.warning,
                "You appear to be offline",
                message.unwrap_or_else(|| "Check your connection and try again.".to_string()),
                Some(("browser-retry", "Retry", false)),
                tokens,
                cx,
            )
            .into_any_element(),
            BrowserDisplayState::Failed => state_panel(
                Icon::TriangleExclamationPoint,
                tokens.danger,
                "Could not open page",
                message.unwrap_or_else(|| "The browser encountered an error.".to_string()),
                Some(("browser-retry", "Retry", false)),
                tokens,
                cx,
            )
            .into_any_element(),
            BrowserDisplayState::NoBrowser => state_panel(
                Icon::Globe,
                tokens.text_secondary,
                "No supported browser found",
                "Install Chrome, Edge, Brave or Chromium, or set the path of one as \
                 `browser.executable` in settings."
                    .to_string(),
                None,
                tokens,
                cx,
            )
            .into_any_element(),
            BrowserDisplayState::Empty => state_panel(
                Icon::Globe,
                tokens.text_secondary,
                "Browser ready",
                "Search or enter an address above, or ask the agent to open a page.".to_string(),
                Some(("browser-open-home", "Open home page", true)),
                tokens,
                cx,
            )
            .into_any_element(),
        };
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
